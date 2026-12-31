//! `tairix-rt` — the pure-Rust userland runtime.
//!
//! This is the runtime a **first-party TAIRiX program written in Rust** links:
//! it provides the program's `_start` entry trampoline, idiomatic `abi-v1`
//! syscall wrappers, the [`entry!`] macro that names the program's `main`, and
//! the panic handler. TAIRiX is Rust-only, so its own
//! programs use this runtime and never the C ABI.
//!
//! # Relationship to the C ABI (`crt0` + `abi-sys`)
//!
//! `tairix-crt0` and `tairix-abi-sys` are the curated *System runtime / C ABI*
//! class: a libc-equivalent that exists **solely** so
//! a program **not** written in Rust (C, …) can call `abi-v1`. They are not
//! for TAIRiX's own code. `tairix-rt` is the Rust counterpart; both build on
//! the one shared syscall trap (`tairix-abi-trap`), so the
//! trap assembly is not duplicated.
//!
//! # Not a privileged path
//!
//! The wrappers add **no** authority. Every capability check and input
//! validation happens kernel-side, on the far side of the trap; a Rust program reaches no syscall it could not reach otherwise.
//!
//! # Using it
//!
//! A program is `#![no_std]`, `#![no_main]`, declares its `main`, and hands it
//! to [`entry!`], a freestanding shape the host cannot build as a doctest:
//!
//! ```text
//! #![no_std]
//! #![no_main]
//!
//! use tairix_rt::io::{Stdout, Write};
//!
//! fn main() -> i32 {
//!     i32::from(Stdout.write_all(b"hello\n").is_err())
//! }
//!
//! tairix_rt::entry!(main);
//! ```
//!
//! `tairix-rt` provides `_start`, which validates the kernel-supplied
//! startup vector, installs the per-process stack canary,
//! calls `main`, and routes its return value through the `exit` syscall.
//!
//! # Targets
//!
//! The `_start` trampoline, stack-canary symbols, and panic handler are
//! compiled in only for the three native Tier-1 targets, gated on a
//! build-script-emitted `rt_native_<arch>` cfg (`build.rs`) rather than a
//! target-architecture predicate, so the instruction-set choice stays out of
//! the source tree the `cfg-check` guards. On the host only the
//! host-testable syscall-wrapper marshalling is compiled.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(rt_native, feature(alloc_error_handler))]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

extern crate alloc;

use core::sync::atomic::AtomicU32;
use tairix_abi::cpufreq::{CpuFreqLimits, CpuFreqTarget};
use tairix_abi::driver::{DmaAccess, DmaCaching, DmaReach, RegionCaching};
use tairix_abi::elevate::{elevate_endpoint, ElevateReply, ElevateRequest, ELEVATE_MAX_REQUEST};
use tairix_abi::fs::{
    Access, AtFlags, LinkFlags, NodeExpect, PathAt, RenameFlags, UnlinkFlags, FD_CWD,
};
use tairix_abi::input::{KeyEdge, PointerInput};
use tairix_abi::notice::{Notice, NoticeTopic, NOTICE_PAYLOAD_MAX};
pub use tairix_abi::seat::ReleaseSurface;
use tairix_abi::touch::TouchFrame;
use tairix_abi::waitset::{WaitSetOp, WaitSourceKind};
use tairix_abi::{
    BootFacts, BootId, BootSession, CapabilityId, Errno, FileStat, HwNode, HwRemoveFlags,
    InputMode, LimitKind, LockConflict, LockFlags, LockMode, LockRange, MapFlags, OpenFlags,
    Origin, PeerWatchOp, PortWidth, PowerAction, ProcId, RandomFlags, ReaddirFrom, ResourceLimit,
    SchedPriority, ShareTerms, Signal, SignalIntakeOp, SyscallNumber, TerminalSize, Time64,
    TimesChange, TimesKept, WaitFlags, WaitStatus, WallClockReading, WallTimeState, BOOT_ID_LEN,
    CONSOLE_INHERIT, ORIGIN_WIRE_LEN, READDIR_BATCH_MAX, SPAWN_UID_INHERIT, STDIN,
    TERMINAL_SIZE_WIRE_LEN,
};
use tairix_abi_trap::raw_syscall;
use tairix_util::secret::{secret_file_admissible, SecretFileRefusal, Wiped, WipedBuf};

#[cfg(rt_native)]
mod start;

mod startup;

pub mod cachereport;

pub mod changenotice;

mod code;
pub use code::stage_code;

pub mod copy;

pub mod io;

pub mod keys;

pub mod net;

pub mod pressure;

mod replace;
pub use replace::{replace_file, replace_with_link, staging_name, NewLink, ParentDir};

pub mod room;

pub mod servicenotice;

pub mod services;

pub mod shm;

pub mod submit;

pub mod sync;

pub mod thread;

pub mod work;

pub use startup::{arg, arg_count, args, cpu_features, env, env_count, env_var};

// The `mem_map`-backed global allocator. Compiled for the native targets that
// register it as the `#[global_allocator]`, and for host unit tests of its pure
// `HeapState` bookkeeping. A plain host build (no allocator to register, no
// tests) needs neither, so the module is left out there to keep it dead-code
// free.
#[cfg(any(rt_native, test))]
mod heap;

/// `exit` syscall number, read from the `abi-v1` source of truth so this
/// crate can never disagree with the table.
const NUM_EXIT: u64 = SyscallNumber::EXIT.as_u16() as u64;

/// `stream_write` syscall number (as above).
const NUM_STREAM_WRITE: u64 = SyscallNumber::STREAM_WRITE.as_u16() as u64;

/// `stream_read` syscall number (as above).
const NUM_STREAM_READ: u64 = SyscallNumber::STREAM_READ.as_u16() as u64;

/// `yield` syscall number (as above).
const NUM_YIELD: u64 = SyscallNumber::YIELD.as_u16() as u64;

/// `spawn` syscall number (as above).
const NUM_SPAWN: u64 = SyscallNumber::SPAWN.as_u16() as u64;
const NUM_PIPE_CREATE: u64 = SyscallNumber::PIPE_CREATE.as_u16() as u64;

/// `pty_create` syscall number (as above).
const NUM_PTY_CREATE: u64 = SyscallNumber::PTY_CREATE.as_u16() as u64;

/// `pty_set_size` syscall number (as above).
const NUM_PTY_SET_SIZE: u64 = SyscallNumber::PTY_SET_SIZE.as_u16() as u64;

/// `mem_map` syscall number (as above).
const NUM_MEM_MAP: u64 = SyscallNumber::MEM_MAP.as_u16() as u64;

/// `mem_unmap` syscall number (as above).
const NUM_MEM_UNMAP: u64 = SyscallNumber::MEM_UNMAP.as_u16() as u64;

/// `mem_pin` syscall number (as above).
const NUM_MEM_PIN: u64 = SyscallNumber::MEM_PIN.as_u16() as u64;
/// `signal_intake` syscall number (as above).
const NUM_SIGNAL_INTAKE: u64 = SyscallNumber::SIGNAL_INTAKE.as_u16() as u64;
/// `cap_query` syscall number (as above).
const NUM_CAP_QUERY: u64 = SyscallNumber::CAP_QUERY.as_u16() as u64;
/// `cap_delegate` syscall number (as above).
const NUM_CAP_DELEGATE: u64 = SyscallNumber::CAP_DELEGATE.as_u16() as u64;
/// `sched_set_realtime` syscall number (as above).
const NUM_SCHED_SET_REALTIME: u64 = SyscallNumber::SCHED_SET_REALTIME.as_u16() as u64;

/// `sched_set_priority` syscall number (as above).
const NUM_SCHED_SET_PRIORITY: u64 = SyscallNumber::SCHED_SET_PRIORITY.as_u16() as u64;

/// `system_power` syscall number (as above).
const NUM_SYSTEM_POWER: u64 = SyscallNumber::SYSTEM_POWER.as_u16() as u64;

/// `mem_unpin` syscall number (as above).
const NUM_MEM_UNPIN: u64 = SyscallNumber::MEM_UNPIN.as_u16() as u64;

/// `file_map` syscall number (as above).
const NUM_FILE_MAP: u64 = SyscallNumber::FILE_MAP.as_u16() as u64;

/// `file_unmap` syscall number (as above).
const NUM_FILE_UNMAP: u64 = SyscallNumber::FILE_UNMAP.as_u16() as u64;

/// `volume_attach` syscall number (as above).
const NUM_VOLUME_ATTACH: u64 = SyscallNumber::VOLUME_ATTACH.as_u16() as u64;

/// `volume_detach` syscall number (as above).
const NUM_VOLUME_DETACH: u64 = SyscallNumber::VOLUME_DETACH.as_u16() as u64;
/// `volume_retitle` syscall number (as above).
const NUM_VOLUME_RETITLE: u64 = SyscallNumber::VOLUME_RETITLE.as_u16() as u64;
/// `volume_replay` syscall number (as above).
const NUM_VOLUME_REPLAY: u64 = SyscallNumber::VOLUME_REPLAY.as_u16() as u64;
/// `volume_read` syscall number (as above).
const NUM_VOLUME_READ: u64 = SyscallNumber::VOLUME_READ.as_u16() as u64;
/// `volume_write` syscall number (as above).
const NUM_VOLUME_WRITE: u64 = SyscallNumber::VOLUME_WRITE.as_u16() as u64;
/// `volume_ctl` syscall number (as above).
const NUM_VOLUME_CTL: u64 = SyscallNumber::VOLUME_CTL.as_u16() as u64;
/// `volume_serve` syscall number (as above).
const NUM_VOLUME_SERVE: u64 = SyscallNumber::VOLUME_SERVE.as_u16() as u64;
/// `fsserve_offer` syscall number (as above).
const NUM_FSSERVE_OFFER: u64 = SyscallNumber::FSSERVE_OFFER.as_u16() as u64;
/// `fsserve_attach` syscall number (as above).
const NUM_FSSERVE_ATTACH: u64 = SyscallNumber::FSSERVE_ATTACH.as_u16() as u64;
/// `fsserve_ctl` syscall number (as above).
const NUM_FSSERVE_CTL: u64 = SyscallNumber::FSSERVE_CTL.as_u16() as u64;
/// `view_bind` syscall number (as above).
const NUM_VIEW_BIND: u64 = SyscallNumber::VIEW_BIND.as_u16() as u64;
/// `view_unbind` syscall number (as above).
const NUM_VIEW_UNBIND: u64 = SyscallNumber::VIEW_UNBIND.as_u16() as u64;
/// `image_attach` syscall number (as above).
const NUM_IMAGE_ATTACH: u64 = SyscallNumber::IMAGE_ATTACH.as_u16() as u64;
/// `archive_read` syscall number (as above).
const NUM_ARCHIVE_READ: u64 = SyscallNumber::ARCHIVE_READ.as_u16() as u64;
/// `archive_write` syscall number (as above).
const NUM_ARCHIVE_WRITE: u64 = SyscallNumber::ARCHIVE_WRITE.as_u16() as u64;

/// `mmio_map` syscall number (as above).
const NUM_MMIO_MAP: u64 = SyscallNumber::MMIO_MAP.as_u16() as u64;
const NUM_MMIO_UNMAP: u64 = SyscallNumber::MMIO_UNMAP.as_u16() as u64;
const NUM_PORT_READ: u64 = SyscallNumber::PORT_READ.as_u16() as u64;
const NUM_PORT_WRITE: u64 = SyscallNumber::PORT_WRITE.as_u16() as u64;

/// `dma_alloc` syscall number (as above).
const NUM_DMA_ALLOC: u64 = SyscallNumber::DMA_ALLOC.as_u16() as u64;

/// `dma_free` syscall number (as above).
const NUM_DMA_FREE: u64 = SyscallNumber::DMA_FREE.as_u16() as u64;

/// `dma_quiesced` syscall number (as above).
const NUM_DMA_QUIESCED: u64 = SyscallNumber::DMA_QUIESCED.as_u16() as u64;
/// `dma_context_create` syscall number (as above).
const NUM_DMA_CONTEXT_CREATE: u64 = SyscallNumber::DMA_CONTEXT_CREATE.as_u16() as u64;
/// `dma_context_select` syscall number (as above).
const NUM_DMA_CONTEXT_SELECT: u64 = SyscallNumber::DMA_CONTEXT_SELECT.as_u16() as u64;
/// `dma_context_end` syscall number (as above).
const NUM_DMA_CONTEXT_END: u64 = SyscallNumber::DMA_CONTEXT_END.as_u16() as u64;
/// `device_reset` syscall number (as above).
const NUM_DEVICE_RESET: u64 = SyscallNumber::DEVICE_RESET.as_u16() as u64;
const NUM_SYSTEM_CONFIG_READ: u64 = SyscallNumber::SYSTEM_CONFIG_READ.as_u16() as u64;

/// `shm_create_dma` syscall number (as above).
const NUM_SHM_CREATE_DMA: u64 = SyscallNumber::SHM_CREATE_DMA.as_u16() as u64;

/// `dma_region_map` syscall number (as above).
const NUM_DMA_REGION_MAP: u64 = SyscallNumber::DMA_REGION_MAP.as_u16() as u64;
/// `dma_region_unmap` syscall number (as above).
const NUM_DMA_REGION_UNMAP: u64 = SyscallNumber::DMA_REGION_UNMAP.as_u16() as u64;
/// `shm_sync` syscall number (as above).
const NUM_SHM_SYNC: u64 = SyscallNumber::SHM_SYNC.as_u16() as u64;
/// `shm_lives` syscall number (as above).
const NUM_SHM_LIVES: u64 = SyscallNumber::SHM_LIVES.as_u16() as u64;

/// `shm_grant_peer` syscall number (as above).
const NUM_SHM_GRANT_PEER: u64 = SyscallNumber::SHM_GRANT_PEER.as_u16() as u64;

/// `shm_grant_to` syscall number (as above).
const NUM_SHM_GRANT_TO: u64 = SyscallNumber::SHM_GRANT_TO.as_u16() as u64;

/// `call_peer_holds` syscall number (as above).
const NUM_CALL_PEER_HOLDS: u64 = SyscallNumber::CALL_PEER_HOLDS.as_u16() as u64;

/// `peer_watch` syscall number (as above).
const NUM_PEER_WATCH: u64 = SyscallNumber::PEER_WATCH.as_u16() as u64;

/// `call_peer_node` syscall number (as above).
const NUM_CALL_PEER_NODE: u64 = SyscallNumber::CALL_PEER_NODE.as_u16() as u64;

/// `wait` syscall number (as above).
const NUM_WAIT: u64 = SyscallNumber::WAIT.as_u16() as u64;

/// `signal` syscall number (as above).
const NUM_SIGNAL: u64 = SyscallNumber::SIGNAL.as_u16() as u64;

/// `console_foreground` syscall number (as above).
const NUM_CONSOLE_FOREGROUND: u64 = SyscallNumber::CONSOLE_FOREGROUND.as_u16() as u64;

/// `foreground_held` syscall number (as above).
const NUM_FOREGROUND_HELD: u64 = SyscallNumber::FOREGROUND_HELD.as_u16() as u64;

/// `ipc_send` syscall number (as above).
const NUM_IPC_SEND: u64 = SyscallNumber::IPC_SEND.as_u16() as u64;
/// Raw number of the `port_resolve` syscall.
const NUM_PORT_RESOLVE: u64 = SyscallNumber::PORT_RESOLVE.as_u16() as u64;

/// `rlimit_get` syscall number (as above).
const NUM_RLIMIT_GET: u64 = SyscallNumber::RLIMIT_GET.as_u16() as u64;

/// `rlimit_set` syscall number (as above).
const NUM_RLIMIT_SET: u64 = SyscallNumber::RLIMIT_SET.as_u16() as u64;

/// `users_db_read` syscall number (as above).
const NUM_USERS_DB_READ: u64 = SyscallNumber::USERS_DB_READ.as_u16() as u64;

/// `users_db_wait` syscall number (as above).
const NUM_USERS_DB_WAIT: u64 = SyscallNumber::USERS_DB_WAIT.as_u16() as u64;

/// `users_admin` syscall number (as above).
const NUM_USERS_ADMIN: u64 = SyscallNumber::USERS_ADMIN.as_u16() as u64;

/// `ntlm_capture` syscall number (as above).
const NUM_NTLM_CAPTURE: u64 = SyscallNumber::NTLM_CAPTURE.as_u16() as u64;

/// `ntlm_verify` syscall number (as above).
const NUM_NTLM_VERIFY: u64 = SyscallNumber::NTLM_VERIFY.as_u16() as u64;

/// `console_count` syscall number (as above).
const NUM_CONSOLE_COUNT: u64 = SyscallNumber::CONSOLE_COUNT.as_u16() as u64;

/// `stream_input_mode` syscall number (as above).
const NUM_STREAM_INPUT_MODE: u64 = SyscallNumber::STREAM_INPUT_MODE.as_u16() as u64;

/// `terminal_purge` syscall number (as above).
const NUM_TERMINAL_PURGE: u64 = SyscallNumber::TERMINAL_PURGE.as_u16() as u64;

/// `key_inject` syscall number (as above).
const NUM_KEY_INJECT: u64 = SyscallNumber::KEY_INJECT.as_u16() as u64;

/// `display_acquire` syscall number (as above).
const NUM_DISPLAY_ACQUIRE: u64 = SyscallNumber::DISPLAY_ACQUIRE.as_u16() as u64;

/// `display_release` syscall number (as above).
const NUM_DISPLAY_RELEASE: u64 = SyscallNumber::DISPLAY_RELEASE.as_u16() as u64;

/// `keyboard_read` syscall number (as above).
const NUM_KEYBOARD_READ: u64 = SyscallNumber::KEYBOARD_READ.as_u16() as u64;

/// `pointer_inject` syscall number (as above).
const NUM_POINTER_INJECT: u64 = SyscallNumber::POINTER_INJECT.as_u16() as u64;

/// `pointer_read` syscall number (as above).
const NUM_POINTER_READ: u64 = SyscallNumber::POINTER_READ.as_u16() as u64;

/// `touch_inject` syscall number (as above).
const NUM_TOUCH_INJECT: u64 = SyscallNumber::TOUCH_INJECT.as_u16() as u64;

/// `touch_read` syscall number (as above).
const NUM_TOUCH_READ: u64 = SyscallNumber::TOUCH_READ.as_u16() as u64;

/// `seat_switch` syscall number (as above).
const NUM_SEAT_SWITCH: u64 = SyscallNumber::SEAT_SWITCH.as_u16() as u64;

/// `seat_revoke` syscall number (as above).
const NUM_SEAT_REVOKE: u64 = SyscallNumber::SEAT_REVOKE.as_u16() as u64;

/// `seat_give` syscall number (as above).
const NUM_SEAT_GIVE: u64 = SyscallNumber::SEAT_GIVE.as_u16() as u64;

/// `spawn_prepare` syscall number (as above).
const NUM_SPAWN_PREPARE: u64 = SyscallNumber::SPAWN_PREPARE.as_u16() as u64;

/// `resource_grants` syscall number (as above).
const NUM_RESOURCE_GRANTS: u64 = SyscallNumber::RESOURCE_GRANTS.as_u16() as u64;

/// `clock_get` syscall number (as above).
const NUM_CLOCK_GET: u64 = SyscallNumber::CLOCK_GET.as_u16() as u64;

/// `boot_session_get` syscall number (as above).
const NUM_BOOT_SESSION_GET: u64 = SyscallNumber::BOOT_SESSION_GET.as_u16() as u64;

/// `latency_watch` syscall number (as above).
const NUM_LATENCY_WATCH: u64 = SyscallNumber::LATENCY_WATCH.as_u16() as u64;

/// `self_origin` syscall number (as above).
const NUM_SELF_ORIGIN: u64 = SyscallNumber::SELF_ORIGIN.as_u16() as u64;

/// `hw_tree_read` syscall number (as above).
const NUM_HW_TREE_READ: u64 = SyscallNumber::HW_TREE_READ.as_u16() as u64;

/// `hw_tree_wait` syscall number (as above).
const NUM_HW_TREE_WAIT: u64 = SyscallNumber::HW_TREE_WAIT.as_u16() as u64;

/// `random_get` syscall number (as above).
const NUM_RANDOM_GET: u64 = SyscallNumber::RANDOM_GET.as_u16() as u64;

/// `ipc_call` syscall number (as above).
const NUM_IPC_CALL: u64 = SyscallNumber::IPC_CALL.as_u16() as u64;

/// `irq_bind` syscall number (as above).
const NUM_IRQ_BIND: u64 = SyscallNumber::IRQ_BIND.as_u16() as u64;

/// `irq_wait` syscall number (as above).
const NUM_IRQ_WAIT: u64 = SyscallNumber::IRQ_WAIT.as_u16() as u64;
const NUM_IRQ_REARM: u64 = SyscallNumber::IRQ_REARM.as_u16() as u64;

/// `call_create` syscall number (as above).
const NUM_CALL_CREATE: u64 = SyscallNumber::CALL_CREATE.as_u16() as u64;

/// `call_recv` syscall number (as above).
const NUM_CALL_RECV: u64 = SyscallNumber::CALL_RECV.as_u16() as u64;

/// `call_reply` syscall number (as above).
const NUM_CALL_REPLY: u64 = SyscallNumber::CALL_REPLY.as_u16() as u64;

/// `call_post` syscall number (as above).
const NUM_CALL_POST: u64 = SyscallNumber::CALL_POST.as_u16() as u64;

/// `call_reap` syscall number (as above).
const NUM_CALL_REAP: u64 = SyscallNumber::CALL_REAP.as_u16() as u64;

/// `call_cancel` syscall number (as above).
const NUM_CALL_CANCEL: u64 = SyscallNumber::CALL_CANCEL.as_u16() as u64;

/// `call_await` syscall number (as above).
const NUM_CALL_AWAIT: u64 = SyscallNumber::CALL_AWAIT.as_u16() as u64;

/// `log_emit` syscall number (as above).
const NUM_LOG_EMIT: u64 = SyscallNumber::LOG_EMIT.as_u16() as u64;

/// `hw_emit_node` syscall number (as above).
const NUM_HW_EMIT_NODE: u64 = SyscallNumber::HW_EMIT_NODE.as_u16() as u64;

/// `hw_remove_node` syscall number (as above).
const NUM_HW_REMOVE_NODE: u64 = SyscallNumber::HW_REMOVE_NODE.as_u16() as u64;

/// `hw_node_health` syscall number (as above).
const NUM_HW_NODE_HEALTH: u64 = SyscallNumber::HW_NODE_HEALTH.as_u16() as u64;

/// `hw_self_node` syscall number (as above).
const NUM_HW_SELF_NODE: u64 = SyscallNumber::HW_SELF_NODE.as_u16() as u64;

/// `hw_node_settle` syscall number (as above).
const NUM_HW_NODE_SETTLE: u64 = SyscallNumber::HW_NODE_SETTLE.as_u16() as u64;

/// `hw_node_key_source` syscall number (as above).
const NUM_HW_NODE_KEY_SOURCE: u64 = SyscallNumber::HW_NODE_KEY_SOURCE.as_u16() as u64;

/// `console_adopt` syscall number (as above).
const NUM_CONSOLE_ADOPT: u64 = SyscallNumber::CONSOLE_ADOPT.as_u16() as u64;

/// `console_damage` syscall number (as above).
const NUM_CONSOLE_DAMAGE: u64 = SyscallNumber::CONSOLE_DAMAGE.as_u16() as u64;

/// `console_relinquish` syscall number (as above).
const NUM_CONSOLE_RELINQUISH: u64 = SyscallNumber::CONSOLE_RELINQUISH.as_u16() as u64;

/// `shm_create` syscall number (as above).
const NUM_SHM_CREATE: u64 = SyscallNumber::SHM_CREATE.as_u16() as u64;

/// `shm_map` syscall number (as above).
const NUM_SHM_MAP: u64 = SyscallNumber::SHM_MAP.as_u16() as u64;

/// `shm_unmap` syscall number (as above).
const NUM_SHM_UNMAP: u64 = SyscallNumber::SHM_UNMAP.as_u16() as u64;

/// `shm_grant` syscall number (as above).
const NUM_SHM_GRANT: u64 = SyscallNumber::SHM_GRANT.as_u16() as u64;

/// `call_grant` syscall number (as above).
const NUM_CALL_GRANT: u64 = SyscallNumber::CALL_GRANT.as_u16() as u64;

/// `call_peer_seat` syscall number (as above).
const NUM_CALL_PEER_SEAT: u64 = SyscallNumber::CALL_PEER_SEAT.as_u16() as u64;

/// `call_peer_port` syscall number (as above).
const NUM_CALL_PEER_PORT: u64 = SyscallNumber::CALL_PEER_PORT.as_u16() as u64;

/// `waitset_create` syscall number (as above).
const NUM_WAITSET_CREATE: u64 = SyscallNumber::WAITSET_CREATE.as_u16() as u64;

/// `waitset_ctl` syscall number (as above).
const NUM_WAITSET_CTL: u64 = SyscallNumber::WAITSET_CTL.as_u16() as u64;

/// `waitset_wait` syscall number (as above).
const NUM_WAITSET_WAIT: u64 = SyscallNumber::WAITSET_WAIT.as_u16() as u64;

/// `msi_alloc` syscall number (as above).
const NUM_MSI_ALLOC: u64 = SyscallNumber::MSI_ALLOC.as_u16() as u64;

/// `fs_open` syscall number (as above).
const NUM_FS_OPEN: u64 = SyscallNumber::FS_OPEN.as_u16() as u64;

/// `fs_close` syscall number (as above).
const NUM_FS_CLOSE: u64 = SyscallNumber::FS_CLOSE.as_u16() as u64;

/// `fs_lock` syscall number (as above).
const NUM_FS_LOCK: u64 = SyscallNumber::FS_LOCK.as_u16() as u64;

/// `fs_lock_query` syscall number (as above).
const NUM_FS_LOCK_QUERY: u64 = SyscallNumber::FS_LOCK_QUERY.as_u16() as u64;

/// `fs_lease` syscall number (as above).
const NUM_FS_LEASE: u64 = SyscallNumber::FS_LEASE.as_u16() as u64;

/// `fs_lease_query` syscall number (as above).
const NUM_FS_LEASE_QUERY: u64 = SyscallNumber::FS_LEASE_QUERY.as_u16() as u64;

/// `fs_lease_breaks` syscall number (as above).
const NUM_FS_LEASE_BREAKS: u64 = SyscallNumber::FS_LEASE_BREAKS.as_u16() as u64;

/// `fs_read` syscall number (as above).
const NUM_FS_READ: u64 = SyscallNumber::FS_READ.as_u16() as u64;

/// `fs_write` syscall number (as above).
const NUM_FS_WRITE: u64 = SyscallNumber::FS_WRITE.as_u16() as u64;

/// `fs_readdir` syscall number (as above).
const NUM_FS_READDIR: u64 = SyscallNumber::FS_READDIR.as_u16() as u64;

/// `fs_watch` syscall number (as above).
const NUM_FS_WATCH: u64 = SyscallNumber::FS_WATCH.as_u16() as u64;

/// `fs_watch_read` syscall number (as above).
const NUM_FS_WATCH_READ: u64 = SyscallNumber::FS_WATCH_READ.as_u16() as u64;

/// `fs_stat` syscall number (as above).
const NUM_FS_STAT: u64 = SyscallNumber::FS_STAT.as_u16() as u64;

/// `fs_truncate` syscall number (as above).
const NUM_FS_TRUNCATE: u64 = SyscallNumber::FS_TRUNCATE.as_u16() as u64;

/// `fs_seek_region` syscall number (as above).
const NUM_FS_SEEK_REGION: u64 = SyscallNumber::FS_SEEK_REGION.as_u16() as u64;

/// `fs_punch` syscall number (as above).
const NUM_FS_PUNCH: u64 = SyscallNumber::FS_PUNCH.as_u16() as u64;

/// `fs_sync` syscall number (as above).
const NUM_FS_SYNC: u64 = SyscallNumber::FS_SYNC.as_u16() as u64;

/// `fs_mkdir` syscall number (as above).
const NUM_FS_MKDIR: u64 = SyscallNumber::FS_MKDIR.as_u16() as u64;

/// `fs_umask` syscall number (as above).
const NUM_FS_UMASK: u64 = SyscallNumber::FS_UMASK.as_u16() as u64;

/// `fs_unlink` syscall number (as above).
const NUM_FS_UNLINK: u64 = SyscallNumber::FS_UNLINK.as_u16() as u64;
const NUM_FS_RENAME: u64 = SyscallNumber::FS_RENAME.as_u16() as u64;

/// `fs_symlink` syscall number (as above).
const NUM_FS_SYMLINK: u64 = SyscallNumber::FS_SYMLINK.as_u16() as u64;

/// `fs_readlink` syscall number (as above).
const NUM_FS_READLINK: u64 = SyscallNumber::FS_READLINK.as_u16() as u64;
const NUM_FS_LINK: u64 = SyscallNumber::FS_LINK.as_u16() as u64;
const NUM_FS_REALPATH: u64 = SyscallNumber::FS_REALPATH.as_u16() as u64;

/// `fs_set_mode` syscall number (as above).
const NUM_FS_SET_MODE: u64 = SyscallNumber::FS_SET_MODE.as_u16() as u64;
/// `fs_set_times` syscall number (as above).
const NUM_FS_SET_TIMES: u64 = SyscallNumber::FS_SET_TIMES.as_u16() as u64;
/// `fs_volume_stats` syscall number (as above).
const NUM_FS_VOLUME_STATS: u64 = SyscallNumber::FS_VOLUME_STATS.as_u16() as u64;

/// `fs_set_owner` syscall number (as above).
const NUM_FS_SET_OWNER: u64 = SyscallNumber::FS_SET_OWNER.as_u16() as u64;

/// `fs_attr_*` syscall numbers (as above).
const NUM_FS_ATTR_GET: u64 = SyscallNumber::FS_ATTR_GET.as_u16() as u64;
const NUM_FS_ATTR_SET: u64 = SyscallNumber::FS_ATTR_SET.as_u16() as u64;
const NUM_FS_ATTR_LIST: u64 = SyscallNumber::FS_ATTR_LIST.as_u16() as u64;
const NUM_FS_ATTR_REMOVE: u64 = SyscallNumber::FS_ATTR_REMOVE.as_u16() as u64;

/// `fs_access` syscall number (as above).
const NUM_FS_ACCESS: u64 = SyscallNumber::FS_ACCESS.as_u16() as u64;
/// `port_bind` syscall number (as above).
const NUM_PORT_BIND: u64 = SyscallNumber::PORT_BIND.as_u16() as u64;
/// `port_admit` syscall number (as above).
const NUM_PORT_ADMIT: u64 = SyscallNumber::PORT_ADMIT.as_u16() as u64;
const NUM_PORT_UNBIND: u64 = SyscallNumber::PORT_UNBIND.as_u16() as u64;
const NUM_CALL_DESTROY: u64 = SyscallNumber::CALL_DESTROY.as_u16() as u64;
const NUM_WAITSET_CLOSE: u64 = SyscallNumber::WAITSET_CLOSE.as_u16() as u64;
/// `ipc_recv` syscall number (as above).
const NUM_IPC_RECV: u64 = SyscallNumber::IPC_RECV.as_u16() as u64;

/// `call_peer_origin` syscall number (as above).
const NUM_CALL_PEER_ORIGIN: u64 = SyscallNumber::CALL_PEER_ORIGIN.as_u16() as u64;

/// `child_origin` syscall number (as above).
const NUM_CHILD_ORIGIN: u64 = SyscallNumber::CHILD_ORIGIN.as_u16() as u64;

/// `code_install` syscall number (as above).
const NUM_CODE_INSTALL: u64 = SyscallNumber::CODE_INSTALL.as_u16() as u64;

/// `wall_time_get` syscall number (as above).
const NUM_WALL_TIME_GET: u64 = SyscallNumber::WALL_TIME_GET.as_u16() as u64;

/// `wall_time_set` syscall number (as above).
const NUM_WALL_TIME_SET: u64 = SyscallNumber::WALL_TIME_SET.as_u16() as u64;

/// `boot_id_get` syscall number (as above).
const NUM_BOOT_ID_GET: u64 = SyscallNumber::BOOT_ID_GET.as_u16() as u64;

/// `boot_facts_get` syscall number (as above).
const NUM_BOOT_FACTS_GET: u64 = SyscallNumber::BOOT_FACTS_GET.as_u16() as u64;

/// `sysinfo_introspect` syscall number (as above).
const NUM_SYSINFO_INTROSPECT: u64 = SyscallNumber::SYSINFO_INTROSPECT.as_u16() as u64;

/// `terminal_size` syscall number (as above).
const NUM_TERMINAL_SIZE: u64 = SyscallNumber::TERMINAL_SIZE.as_u16() as u64;

/// `fs_chdir` syscall number (as above).
const NUM_FS_CHDIR: u64 = SyscallNumber::FS_CHDIR.as_u16() as u64;

/// `fs_getcwd` syscall number (as above).
const NUM_FS_GETCWD: u64 = SyscallNumber::FS_GETCWD.as_u16() as u64;

/// `resource_open` syscall number (as above).
const NUM_RESOURCE_OPEN: u64 = SyscallNumber::RESOURCE_OPEN.as_u16() as u64;

/// `fd_grant` syscall number (as above).
const NUM_FD_GRANT: u64 = SyscallNumber::FD_GRANT.as_u16() as u64;

/// `fd_redeem` syscall number (as above).
const NUM_FD_REDEEM: u64 = SyscallNumber::FD_REDEEM.as_u16() as u64;
const NUM_FD_DUP: u64 = SyscallNumber::FD_DUP.as_u16() as u64;

/// `fd_redeem_from` syscall number (as above).
const NUM_FD_REDEEM_FROM: u64 = SyscallNumber::FD_REDEEM_FROM.as_u16() as u64;

/// `fd_grant_location` syscall number (as above).
const NUM_FD_GRANT_LOCATION: u64 = SyscallNumber::FD_GRANT_LOCATION.as_u16() as u64;

/// `fd_redeem_location` syscall number (as above).
const NUM_FD_REDEEM_LOCATION: u64 = SyscallNumber::FD_REDEEM_LOCATION.as_u16() as u64;

/// `shm_map_from` syscall number (as above).
const NUM_SHM_MAP_FROM: u64 = SyscallNumber::SHM_MAP_FROM.as_u16() as u64;
/// `share_map` syscall number (as above).
const NUM_SHARE_MAP: u64 = SyscallNumber::SHARE_MAP.as_u16() as u64;

/// `thread_create` syscall number (as above).
const NUM_THREAD_CREATE: u64 = SyscallNumber::THREAD_CREATE.as_u16() as u64;

/// `thread_exit` syscall number (as above).
const NUM_THREAD_EXIT: u64 = SyscallNumber::THREAD_EXIT.as_u16() as u64;

/// `cpufreq_bind` syscall number (as above).
const NUM_CPUFREQ_BIND: u64 = SyscallNumber::CPUFREQ_BIND.as_u16() as u64;

/// `cpufreq_wait` syscall number (as above).
const NUM_CPUFREQ_WAIT: u64 = SyscallNumber::CPUFREQ_WAIT.as_u16() as u64;

/// `notice_read` syscall number (as above).
const NUM_NOTICE_READ: u64 = SyscallNumber::NOTICE_READ.as_u16() as u64;

/// `notice_publish` syscall number (as above).
const NUM_NOTICE_PUBLISH: u64 = SyscallNumber::NOTICE_PUBLISH.as_u16() as u64;

/// Marshal a 32-bit signed argument into its register value following the
/// `abi-v1` `I32` convention (sign-extend through `i64`).
#[inline]
#[allow(clippy::cast_sign_loss)] // Reinterpreting the sign-extended bit pattern is the documented I32 convention.
const fn i32_arg(value: i32) -> u64 {
    value as i64 as u64
}

/// Marshal a full-width signed argument (a pid) into its register.
///
/// The whole register is the value, so — unlike [`i32_arg`] — there is no
/// half to sign-extend into.
const fn i64_arg(value: i64) -> u64 {
    value.cast_unsigned()
}

/// The exit code a panic ends a program with: `101`, as the hosted Rust
/// runtime's, distinct from the startup-validation failure.
///
/// **Reserved: no program may use it for a condition of its own**, or its
/// fail-loud exit reads as a panic in the status alone.
pub const EXIT_PANIC: i32 = 101;

/// Terminate the calling process with exit code `code` (`SyscallNumber::EXIT`).
///
/// This never returns. A correct kernel never returns control from `exit`;
/// should it nonetheless do so, this must not return to a caller that has no
/// continuation, so it re-issues `exit`. This is a fail-closed loop over the
/// terminating syscall, not a busy-wait.
pub fn exit(code: i32) -> ! {
    loop {
        // SAFETY: `raw_syscall` is always safe to invoke — the kernel
        // validates the call on the far side of the trap.
        // `exit` consumes the exit code in arg 0 and takes no memory operand.
        unsafe {
            let _ = raw_syscall(NUM_EXIT, [i32_arg(code), 0, 0, 0, 0, 0]);
        }
    }
}

/// Write `bytes` to the descriptor `fd` (`SyscallNumber::STREAM_WRITE`),
/// returning the number of bytes the kernel accepted or the [`Errno`] it
/// refused with.
///
/// The one write primitive the whole userland runtime is built on: the
/// program names only a descriptor it already holds, never a device, so the
/// same binary works whatever the spawner backed the stream with (device
/// independence is a property of the stream layer, not the program). The
/// kernel resolves `fd` against the caller's descriptor table and validates
/// the `(buf, len)` pair against the caller's address space before reading
/// it; a short write (fewer than `bytes.len()`) is valid, so the caller
/// loops.
///
/// A refusal — a missing `CAP_CONSOLE_WRITE`, a descriptor opened read-only,
/// a broken pipe, a faulting buffer — is surfaced as its `Errno` rather than
/// collapsed to a zero count, so a caller can never mistake a failure for a
/// stream that simply accepted nothing. The count is clamped to
/// `bytes.len()` as defence in depth, so a buggy kernel count can never
/// drive an out-of-bounds slice in the caller — exactly as
/// [`stream_read_result`] clamps.
///
/// # Errors
///
/// The [`Errno`] the kernel encoded in its negative result.
#[allow(clippy::cast_possible_truncation)] // usize == u64 on every native target; the clamped count never exceeds `bytes.len()`.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 stream-write encoding (count >= 0, else -errno).
#[allow(clippy::cast_sign_loss)] // The negative (`-errno`) case returns early above; the cast runs only when `written >= 0`.
pub(crate) fn stream_write_result(fd: u32, bytes: &[u8]) -> Result<usize, Errno> {
    let ptr = bytes.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `(buf, len)` against the caller's address space before touching it. `bytes` is a live shared `&[u8]` for the duration
    // of the call, so the `(ptr, len)` pair denotes readable memory.
    let written = unsafe {
        raw_syscall(
            NUM_STREAM_WRITE,
            [u64::from(fd), ptr, bytes.len() as u64, 0, 0, 0],
        )
    } as i64;
    if written < 0 {
        return Err(Errno::from_syscall(written));
    }
    Ok((written as usize).min(bytes.len()))
}

/// Read up to `buf.len()` bytes from the descriptor `fd`
/// (`SyscallNumber::STREAM_READ`) into `buf`, waiting at most `timeout_ns`
/// nanoseconds (`0` waits indefinitely), and return the number of bytes read
/// or the [`Errno`] the kernel refused with.
///
/// The one read primitive the whole userland runtime is built on: the same
/// code path serves fd 0 and any file / pipe / tty / resource-backed
/// descriptor the process holds. The kernel resolves `fd` against the
/// caller's descriptor table and validates the `(buf, len)` pair against the
/// caller's address space before writing it; the stream *backing* owns
/// blocking, so a read with no pending input parks the caller rather than
/// spinning. A short read (fewer than `buf.len()`) is valid, so the caller
/// loops for more.
///
/// `Ok(0)` therefore means end-of-input and nothing else: a refusal (fd not
/// readable, a faulted buffer, [`Errno::TimedOut`] when a bound elapsed with
/// no input) is surfaced as its `Errno`, so a consumer can never silently
/// truncate its input on a failure it mistook for EOF. The count is clamped
/// to `buf.len()` as defence in depth.
///
/// # Errors
///
/// The [`Errno`] the kernel encoded in its negative result.
#[allow(clippy::cast_possible_truncation)] // usize == u64 on every native target; the clamped count never exceeds `buf.len()`.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 stream-read encoding (count >= 0, else -errno).
#[allow(clippy::cast_sign_loss)] // The negative (`-errno`) case returns early above; the cast runs only when `read >= 0`.
pub(crate) fn stream_read_result(fd: u32, buf: &mut [u8], timeout_ns: u64) -> Result<usize, Errno> {
    let len = buf.len() as u64;
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `(buf, len)` against the caller's address space before touching it. `buf` is a live exclusive `&mut [u8]` for the
    // duration of the call, so the `(ptr, len)` pair denotes writable
    // memory the kernel may fill.
    let read =
        unsafe { raw_syscall(NUM_STREAM_READ, [u64::from(fd), ptr, len, timeout_ns, 0, 0]) } as i64;
    if read < 0 {
        return Err(Errno::from_syscall(read));
    }
    Ok((read as usize).min(buf.len()))
}

/// Set the read line discipline of standard input (fd 0)
/// (`SyscallNumber::STREAM_INPUT_MODE`), returning the raw signed register
/// (`0` on success, else `-errno`).
///
/// The console defaults to [`InputMode::Cooked`], so an interactive user
/// sees what they type at an [`io::Stdin`] read. A program reading a secret it
/// must not render selects [`InputMode::Secret`] (echo suppressed, the
/// activity indicator shown instead — login's password read); a full-screen
/// program that paints its own display selects [`InputMode::Raw`] (echo
/// suppressed, nothing drawn). Either way the caller restores
/// [`InputMode::Cooked`] when it is done, so the next program on the console
/// sees the interactive default.
/// Requires `CAP_CONSOLE_READ`; the kernel performs the echo/indicator
/// itself as part of the read line discipline, so no `CAP_CONSOLE_WRITE` is
/// needed. A build with no console wired, or an fd 0 that is not a readable
/// stream, fails closed with `-errno`; the wrapper surfaces it
/// verbatim so the caller decides how to react.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn set_input_mode(mode: InputMode) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates the capability and resolves fd 0
    // before touching any state.
    let ret = unsafe {
        raw_syscall(
            NUM_STREAM_INPUT_MODE,
            [u64::from(STDIN), u64::from(mode.as_u32()), 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Discard everything a finished session left on the terminal behind standard
/// input (`SyscallNumber::TERMINAL_PURGE`), returning the raw signed register
/// (`0` on success, else `-errno`).
///
/// The session boundary of a shared terminal: the caller has just watched a
/// session end on this terminal and is about to hand it to whoever comes next,
/// so nothing the session left — the retained screen (including the one it was
/// not showing), the scrollback of a remote emulator, the keystrokes it typed
/// ahead but never read — may still be there. The read line discipline returns
/// to [`InputMode::Cooked`], so the next reader starts from the interactive
/// default.
///
/// Requires `CAP_CONSOLE_READ` **and** `CAP_CONSOLE_WRITE` (the purge discards
/// queued input as well as retained output) and, like every other terminal
/// control, admits only the terminal's controlling owner. A build with no
/// console wired, or an fd 0 that is not a readable stream, fails closed with
/// `-errno`; the wrapper surfaces it verbatim so the caller decides how to
/// react — a purge it could not perform is a fact its caller must see, never
/// one to swallow.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn purge_terminal() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates both capabilities and resolves fd 0
    // before touching any state.
    let ret = unsafe { raw_syscall(NUM_TERMINAL_PURGE, [u64::from(STDIN), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Inject one key `edge` for seat `seat` (`SyscallNumber::KEY_INJECT`),
/// returning the bytes consumed, else `-errno`.
///
/// A keyboard driver reports only which physical key went down or up; the
/// seat reads what it types under the modifiers, locks and layout every
/// keyboard on that seat shares, and routes the record by who holds the seat
/// — a press typed into the foreground text console, every edge to the
/// desktop's keyboard channel. Requires `CAP_INPUT_INJECT`; an unknown seat
/// is `NotFound`, and a malformed edge or an unwired arbiter fails closed.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn key_inject(seat: u64, edge: &KeyEdge) -> i64 {
    let bytes = edge.to_le_bytes();
    let ptr = bytes.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_INPUT_INJECT`, the seat id, and the `(buf, len)` pair against
    // the caller's address space before reading it. `bytes` is a live
    // stack array for the duration of the call, so the `(ptr, len)` pair
    // denotes readable memory.
    let ret = unsafe { raw_syscall(NUM_KEY_INJECT, [seat, ptr, bytes.len() as u64, 0, 0, 0]) };
    ret as i64
}

/// Acquire ownership of seat `seat` — one display with its keyboard — as an
/// exclusive, owner-tracked lease (`SyscallNumber::DISPLAY_ACQUIRE`,
/// `plans/DISPLAY.md`), returning the minted lease's generation (`>= 1`)
/// on success or `-errno`.
///
/// The compositing window manager calls this when it takes over a screen
/// (`SEAT_PRIMARY` for the boot seat; further seats are minted per
/// discovered display node and enumerated through `SEAT_LIST`): the kernel
/// records the calling task as that seat's owner, so key edges injected for
/// the seat are delivered as [`KeyInput`](tairix_abi::input::KeyInput) records the owner drains with
/// [`keyboard_read`], and the returned generation is the client's lease
/// handle — the display present right is derived from it
/// (`plans/DISPLAY.md` D4), so a stale pre-revoke handle can never be
/// mistaken for the live grant. An unknown seat id fails closed
/// (`NotFound`), a seat the caller is not given ([`seat_give`]) refuses the
/// claim (`PermissionDenied`), as does one held by another task (`SeatBusy`
/// — ownership is never displaced), and a repeat acquire by the holder is
/// refused (`AlreadyExists`). Requires `CAP_DISPLAY` (owning a seat is
/// privileged).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 generation-or-errno encoding (generation >= 1, else -errno).
pub fn display_acquire(seat: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates `CAP_DISPLAY` before touching state.
    let ret = unsafe { raw_syscall(NUM_DISPLAY_ACQUIRE, [seat, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Release seat `seat` and return its keyboard input to the text console
/// (`SyscallNumber::DISPLAY_RELEASE`,
/// `plans/DISPLAY.md`), returning `0` on success or `-errno`.
///
/// `next` states what becomes of the seat's screen: the text console takes
/// it back ([`ReleaseSurface::Text`]), or it is held cleared for the
/// graphical presenter taking over ([`ReleaseSurface::Handover`]) so the gap
/// shows neither this session's pixels nor a replay of a text screen.
///
/// The inverse of [`display_acquire`]; requires `CAP_DISPLAY`. The release
/// is owner-checked: an unknown seat id fails closed (`NotFound`) and a
/// caller that does not hold the seat is refused (`SeatNotOwner`;
/// `SeatRevoked` once, after an administrative eviction) rather than
/// flipping the seat out from under its owner.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn display_release(seat: u64, next: ReleaseSurface) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates `CAP_DISPLAY` before touching state.
    let ret = unsafe { raw_syscall(NUM_DISPLAY_RELEASE, [seat, next.as_u64(), 0, 0, 0, 0]) };
    ret as i64
}

/// Switch a seat's foreground session — retarget which installed text
/// console an unowned seat's input drains to
/// (`SyscallNumber::SEAT_SWITCH`, `plans/DISPLAY.md` D3), returning `0` on
/// success or `-errno`.
///
/// The seat manager (`seatmgr`) calls this to move the foreground across
/// sessions — the `chvt` analogue. Requires `CAP_SEAT_ADMIN` (the
/// seat-multiplexing authority); the kernel validates the seat id and the
/// console index against the installed topology and refuses an unknown
/// either with `NotFound`, and every switch is audit-logged. A held seat
/// keeps routing to its owner until the lease ends.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn seat_switch(seat_id: u64, console: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates `CAP_SEAT_ADMIN` and both indices
    // before touching state.
    let ret = unsafe { raw_syscall(NUM_SEAT_SWITCH, [seat_id, u64::from(console), 0, 0, 0, 0]) };
    ret as i64
}

/// Forcibly revoke a seat's current lease — evict a wedged or
/// switched-away owner (`SyscallNumber::SEAT_REVOKE`, `plans/DISPLAY.md`
/// D3), returning `0` on success or `-errno`.
///
/// The seat manager (`seatmgr`) and the login service call this to reclaim a
/// seat. Requires
/// `CAP_SEAT_ADMIN`; the kernel validates the seat id (`NotFound` for an
/// unknown seat), refuses an unowned seat (`SeatNotOwner` — there is no
/// lease to revoke), and audit-logs every eviction with the evicted
/// owner's task id. The evicted owner's next owner-gated call fails
/// closed with the distinct `SeatRevoked`, so the loss is observable.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn seat_revoke(seat_id: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates `CAP_SEAT_ADMIN` and the seat id
    // before touching state.
    let ret = unsafe { raw_syscall(NUM_SEAT_REVOKE, [seat_id, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Give a seat to the caller's live child `pid` alone, or for `0` to nobody
/// (`SyscallNumber::SEAT_GIVE`, `plans/DISPLAY.md` D14), returning `0` on
/// success or `-errno`.
///
/// Only the party a seat is given to may take it ([`display_acquire`]); a
/// lease already held stands until it ends. Requires `CAP_SEAT_ADMIN`; the
/// kernel refuses an unknown seat, or a `pid` that is no live child of the
/// caller's, with `NotFound`, and audit-logs every call. A whole login session
/// is given its seat with its spawn
/// ([`SPAWN_FLAG_SEAT`](tairix_abi::SPAWN_FLAG_SEAT)).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn seat_give(seat_id: u64, pid: i64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates `CAP_SEAT_ADMIN`, the seat id and the
    // child before touching state.
    let ret = unsafe { raw_syscall(NUM_SEAT_GIVE, [seat_id, i64_arg(pid), 0, 0, 0, 0]) };
    ret as i64
}

/// Have the program at `path`, in one of the system's own stores, read and
/// verified before it is started (`SyscallNumber::SPAWN_PREPARE`), returning
/// `0` once a [`spawn`] of it would wait for no disk, or `-errno`.
///
/// The disk is read only while others leave it alone, and not while the boot is still
/// finding what it goes on from, so the call may take as
/// long as they keep it: made on a thread of its own by a program with anything
/// else to do. A refusal costs nothing but the head start, `OutOfMemory` among
/// them, where there is no room to keep the program. Requires `CAP_PROC_SPAWN`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0 on success, else -errno).
pub fn spawn_prepare(path: &[u8]) -> i64 {
    // SAFETY: the pointer and length name `path`, which outlives the call; the
    // kernel copies the bytes in and validates them before touching state.
    let ret = unsafe {
        raw_syscall(
            NUM_SPAWN_PREPARE,
            [path.as_ptr() as u64, path.len() as u64, 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Read one decoded keyboard event from seat `seat`'s keyboard channel into
/// `buf` (`SyscallNumber::KEYBOARD_READ`, `plans/PI.md`
/// P11), returning the raw signed register (the bytes written — one
/// [`KeyInput`](tairix_abi::input::KeyInput) record's
/// [`KeyInput::WIRE_LEN`](tairix_abi::input::KeyInput::WIRE_LEN), or `0` when the channel is
/// momentarily drained — when non-negative, else `-errno`).
///
/// The task that owns the seat (the window manager) drains the
/// records the kernel routed to it while it held the seat. The kernel
/// validates `CAP_INPUT_READ`, the seat id (`NotFound` for an unknown
/// seat), owner-gates the drain against that seat's live lease (a
/// non-owner is refused with `SeatNotOwner` /
/// `SeatRevoked`), and validates the `(buf, len)` pair against the caller's
/// address space; a `buf` shorter than
/// [`KeyInput::WIRE_LEN`](tairix_abi::input::KeyInput::WIRE_LEN) fails closed with `-errno`. A
/// zero return is a valid empty read, so the caller loops.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn keyboard_read(seat: u64, buf: &mut [u8]) -> i64 {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_INPUT_READ`, the seat id, and the `(buf, len)` pair against the
    // caller's address space before writing it. `buf` is a live exclusive
    // `&mut [u8]` for the duration of the call, so the `(ptr, len)` pair
    // denotes writable memory.
    let ret = unsafe { raw_syscall(NUM_KEYBOARD_READ, [seat, ptr, buf.len() as u64, 0, 0, 0]) };
    ret as i64
}

/// Inject one decoded pointer `record` for seat `seat` into the kernel seat
/// registry (`SyscallNumber::POINTER_INJECT`, `plans/PI.md` P11 — the
/// pointer analogue of [`key_inject`]), returning the raw signed register
/// (the bytes consumed when non-negative, else `-errno`).
///
/// The producer-side call a pointer-input driver issues after decoding a
/// discovered pointing device into a [`PointerInput`] event: `seat` names
/// the seat the device belongs to (`SEAT_PRIMARY` for the boot seat); the
/// kernel validates `CAP_INPUT_INJECT`, the seat id (`NotFound` for an
/// unknown seat), and the `(buf, len)` pair against the caller's address
/// space, decodes the record fail-closed, and routes it by who holds that
/// seat — the whole record delivered to a held seat's pointer channel, or
/// consumed and discarded while the seat is unowned (the text console has
/// no pointer consumer). The driver never chooses the destination. `at_ns`
/// is when the device reported the record, on the monotonic clock, where the
/// driver knows it: the seat's chatter filter measures a button edge by it,
/// and never judges one stated with none. A malformed record or an unwired
/// registry fails closed with `-errno`; the wrapper surfaces the raw signed
/// value so the caller decides how to react.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn pointer_inject(seat: u64, record: &PointerInput, at_ns: Option<u64>) -> i64 {
    let bytes = record.to_le_bytes();
    let ptr = bytes.as_ptr() as usize as u64;
    let at_ns = at_ns.unwrap_or(tairix_abi::input::POINTER_EDGE_UNTIMED);
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_INPUT_INJECT`, the seat id, and the `(buf, len)` pair against
    // the caller's address space before reading it. `bytes` is a live
    // stack array for the duration of the call, so the `(ptr, len)` pair
    // denotes readable memory.
    let ret = unsafe {
        raw_syscall(
            NUM_POINTER_INJECT,
            [seat, ptr, bytes.len() as u64, at_ns, 0, 0],
        )
    };
    ret as i64
}

/// Read one decoded pointer event from seat `seat`'s pointer channel into
/// `buf` (`SyscallNumber::POINTER_READ`, `plans/PI.md` P11 — the pointer
/// analogue of [`keyboard_read`]), returning the raw signed register (the
/// bytes written — one [`TimedPointer`](tairix_abi::input::TimedPointer)
/// record's `WIRE_LEN`, or `0` when the channel is momentarily drained — when
/// non-negative, else `-errno`).
///
/// The task that owns the seat (the window manager) drains the records the
/// kernel routed to it while it held the seat. The kernel validates
/// `CAP_INPUT_READ`, the seat id (`NotFound` for an unknown seat),
/// owner-gates the drain against that seat's live lease (a non-owner is
/// refused with `SeatNotOwner` / `SeatRevoked`), and validates the
/// `(buf, len)` pair against the caller's address space; a `buf` shorter
/// than a record fails closed with `-errno`. A zero return is a valid empty
/// read, so the caller loops.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn pointer_read(seat: u64, buf: &mut [u8]) -> i64 {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_INPUT_READ`, the seat id, and the `(buf, len)` pair against the
    // caller's address space before writing it. `buf` is a live exclusive
    // `&mut [u8]` for the duration of the call, so the `(ptr, len)` pair
    // denotes writable memory.
    let ret = unsafe { raw_syscall(NUM_POINTER_READ, [seat, ptr, buf.len() as u64, 0, 0, 0]) };
    ret as i64
}

/// Inject one touch frame into seat `seat` (`SyscallNumber::TOUCH_INJECT`),
/// returning the raw signed register: the bytes consumed, else `-errno`.
///
/// The kernel validates `CAP_INPUT_INJECT`, the seat and the frame, stamps
/// it with this task and its arrival over whatever the frame states, and
/// queues it for the seat's owner, or discards it while the seat is unowned.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn touch_inject(seat: u64, frame: &TouchFrame) -> i64 {
    let bytes = frame.to_le_bytes();
    let ptr = bytes.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(buf, len)` pair against the caller's address space before reading
    // it, and `bytes` is a live stack array for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_TOUCH_INJECT, [seat, ptr, bytes.len() as u64, 0, 0, 0]) };
    ret as i64
}

/// Read one touch frame from seat `seat`'s touch channel into `buf`
/// (`SyscallNumber::TOUCH_READ`), returning the raw signed register: the
/// bytes written — one [`TouchFrame::WIRE_LEN`] frame, or `0` when the
/// channel is momentarily drained — else `-errno`.
///
/// Owner-gated against the seat's live lease as [`pointer_read`] is; a `buf`
/// shorter than a frame fails closed.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn touch_read(seat: u64, buf: &mut [u8]) -> i64 {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(buf, len)` pair against the caller's address space before writing
    // it, and `buf` is a live exclusive borrow for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_TOUCH_READ, [seat, ptr, buf.len() as u64, 0, 0, 0]) };
    ret as i64
}

/// Enumerate the device-resource grants the kernel minted for the calling
/// driver task into `buf` (`SyscallNumber::RESOURCE_GRANTS`, `plans/PI.md` P10 chunk 5d-2), returning the raw signed
/// register: the total number of bytes written — consecutive
/// [`tairix_abi::hwtree::GrantedResource`] records — when non-negative, else
/// `-errno`.
///
/// A driver process calls this once at start-up to learn the unforgeable
/// handles it passes to [`mmio_map`] / [`dma_alloc`]. It needs no capability
/// (a task reads only its *own* grants); the kernel validates the
/// `(buf, len)` pair against the caller's address space before writing it. A `buf` too small for the whole grant set fails closed
/// with `-errno` (`BufferTooSmall`), so size it for the
/// matched node's resource count; a task with no grants returns `0`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
pub fn resource_grants(buf: &mut [u8]) -> i64 {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(buf, len)` pair against the caller's address space before writing
    // it. `buf` is a live exclusive `&mut [u8]` for the
    // duration of the call, so the `(ptr, len)` pair denotes writable memory.
    let ret = unsafe { raw_syscall(NUM_RESOURCE_GRANTS, [ptr, buf.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// Allocate a message-signalled interrupt (MSI) vector for a PCI function
/// (`SyscallNumber::MSI_ALLOC`), returning the
/// [`tairix_abi::MsiAllocation`] the kernel minted — the virtual interrupt
/// line plus the doorbell `(address, data)` to program into the function's
/// MSI capability.
///
/// A user-space **bus** driver wiring a PCI function for MSI calls this; it
/// is gated by [`tairix_abi::CapabilityId::IRQ_BIND`] (the same privilege the
/// driver needs to `irq_bind` the returned line). The kernel grants the
/// caller [`tairix_abi::MsiAllocation::resource`], so it may both `irq_bind`
/// the line and forward that resource onto a child node it publishes — never
/// ambient authority.
///
/// The vector is the caller's node's: a later driver of the node is given
/// back the vectors an earlier one held, in the order they were allocated,
/// before a new one is minted.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure — most
/// commonly `NotImplemented` on a platform with no MSI controller,
/// `OutOfRange` when the vector space is exhausted, or `PermissionDenied`
/// for a caller loaded for no node — and treats a malformed short reply as a
/// fail-closed error rather than a usable value.
pub fn msi_alloc() -> Result<tairix_abi::MsiAllocation, i64> {
    let mut buf = [0u8; tairix_abi::MsiAllocation::WIRE_LEN];
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_IRQ_BIND` and the `(buf, len)` pair against the caller's address
    // space before writing the encoded allocation. `buf` is a live exclusive
    // local for the duration of the call, so the pair denotes writable memory.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-or-`-errno` encoding.
    let ret = unsafe { raw_syscall(NUM_MSI_ALLOC, [ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // A success that wrote fewer bytes than the record needs is malformed;
    // fail closed rather than decode a partial doorbell. `ret` is
    // non-negative here, so the `try_from` only rejects an impossible value.
    match usize::try_from(ret) {
        Ok(written) if written >= tairix_abi::MsiAllocation::WIRE_LEN => {}
        _ => return Err(-(tairix_abi::Errno::BufferTooSmall as i64)),
    }
    tairix_abi::MsiAllocation::from_bytes(&buf).map_err(|e| -(e as i64))
}

/// Publish a discovered child device `node` into the live hardware tree
/// (`SyscallNumber::HW_EMIT_NODE`), returning the raw signed register: the
/// **kernel-assigned node id** (`≥ 0`) once published, else `-errno`.
///
/// The store owns identity — the emitter cannot choose the id — so this
/// returned id is the one way the emitter learns what it published, which it
/// needs to later retract the node with [`hw_remove_node`] (a USB host
/// controller removing the interface node it emitted on a port-down). A
/// caller that does not retract its nodes (most bus drivers) may ignore it.
///
/// A user-space **bus** driver (a PCIe root complex, a USB host) calls this
/// once per device it enumerates, so the device manager autoloads the
/// matching driver in turn — recursive, data-driven discovery, never a
/// compiled-in list. It is gated by
/// [`tairix_abi::CapabilityId::HW_EMIT`], and the kernel admits the node only
/// when every [`tairix_abi::hwtree::HwResource`] it requests is covered by one
/// of the calling driver's own minted grants, so a child can never carry more
/// authority than its emitter (no ambient authority). A
/// malformed node, an unknown parent, or an out-of-grant resource fails closed
/// with `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 0-or-`-errno` encoding.
pub fn hw_emit_node(node: &HwNode) -> i64 {
    let bytes = node.to_le_bytes();
    let ptr = bytes.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_HW_EMIT` and reads the `(ptr, len)` pair against the caller's
    // address space before decoding it. `bytes` is a live
    // owned array for the duration of the call, so the pair denotes readable
    // memory.
    let ret = unsafe { raw_syscall(NUM_HW_EMIT_NODE, [ptr, bytes.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// Remove a previously-published child device node — and its whole subtree —
/// from the live hardware tree (`SyscallNumber::HW_REMOVE_NODE`), returning the raw signed register: `0` once removed, else
/// `-errno`.
///
/// The symmetric counterpart of [`hw_emit_node`]: a user-space **bus** driver
/// that published a device with [`hw_emit_node`] calls this when the device
/// goes away (a USB port-down, a PCIe hot-remove), so the device manager
/// unloads the driver bound to the vanished node. It is
/// gated by the same [`tairix_abi::CapabilityId::HW_EMIT`], and the kernel
/// retires `node_id` **only** when its parent is the calling driver's own
/// matched node — a child the caller itself published — together with every
/// descendant, so a driver can never remove a node it does not own
/// (no ambient authority). An unknown id, or a node the
/// caller does not own, fails closed with `-errno`.
///
/// `flags` selects the removal posture. [`HwRemoveFlags::empty`] is a
/// **surprise removal** — a device that physically vanished — and always
/// proceeds. [`HwRemoveFlags::ORDERLY`] is the **stop-if-idle** posture an
/// administrator uses to retire a still-present device (stopping an assembled
/// RAID array): the kernel refuses with [`Errno::Busy`] (`-errno`), removing
/// nothing, while a volume is still attached on a block-service endpoint the
/// node declares, so a live mounted volume is never turned into a surprise
/// removal.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 0-or-`-errno` encoding.
pub fn hw_remove_node(node_id: u32, flags: HwRemoveFlags) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_HW_EMIT`, decodes `flags`, and resolves `node_id` against the live
    // tree on the far side of the trap. The call passes no memory operand —
    // `node_id` and the flag word are scalars in args 0 and 1.
    let ret = unsafe {
        raw_syscall(
            NUM_HW_REMOVE_NODE,
            [u64::from(node_id), u64::from(flags.bits()), 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Publish the fault-domain `health` of the interior node the calling driver
/// owns into the live hardware tree (`SyscallNumber::HW_NODE_HEALTH`),
/// returning the raw signed register: `0` once recorded, else `-errno`.
///
/// A bus/hub/controller driver turns a controller-wide blip into *one*
/// fault-domain event by reporting its own node's
/// [`tairix_abi::blkio::FaultDomainState`] here; the device manager's
/// reactive watch then reacts to a coherent recovery episode across the
/// subtree rather than N spurious child removals. This is a **distinct**
/// signal from [`hw_remove_node`] (surprise removal): the node stays
/// present, only its health changes, so a merely-recovering subtree is never
/// torn down. It is gated by the same [`tairix_abi::CapabilityId::HW_EMIT`],
/// and the kernel records the health of the calling driver's *own* matched
/// node (no ambient authority — a driver cannot report another's health). An
/// out-of-range health, a caller with no loaded node, or an absent node
/// fails closed with `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 0-or-`-errno` encoding.
pub fn hw_node_health(health: tairix_abi::blkio::FaultDomainState) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_HW_EMIT`, the health discriminant, and resolves the caller's own
    // node on the far side of the trap. The call passes no memory operand —
    // the health discriminant is a scalar in arg 0.
    let ret = unsafe {
        raw_syscall(
            NUM_HW_NODE_HEALTH,
            [u64::from(health.as_u8()), 0, 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// The calling driver's own node record (`SyscallNumber::HW_SELF_NODE`): the
/// hardware-tree node it was autoloaded for and the keys that node is matched
/// by.
///
/// A leaf block driver locates itself in the topology with it, to read the
/// fault-domain health its ancestors publish; a driver serving a binding
/// family matches the keys against its own bind table to learn its variant.
/// It needs no capability, and the kernel resolves the node from the caller,
/// never from a caller-supplied id.
///
/// # Errors
///
/// `NotFound` for a caller that is not an autoloaded driver, `DeviceOffline`
/// once its node has left the tree, or a refused record.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding.
pub fn hw_self_node() -> Result<tairix_abi::HwSelfNode, Errno> {
    let mut buf = [0u8; tairix_abi::HwSelfNode::WIRE_LEN];
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing it,
    // and `buf` is a live local array for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_HW_SELF_NODE, [ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    let written = usize::try_from(ret).map_err(|_| Errno::from_syscall(ret))?;
    tairix_abi::HwSelfNode::from_bytes(buf.get(..written).ok_or(Errno::BadMagic)?)
}

/// Mark the calling driver's own node settled (`SyscallNumber::HW_NODE_SETTLE`),
/// returning the raw signed register: `0` once recorded, else `-errno`.
///
/// A driver that publishes children calls this once, when everything its
/// device presented as it came up has been published: a child published after
/// it is one that arrived on a running machine, and the device manager knows
/// the boot hardware has stopped appearing. Gated by
/// [`tairix_abi::CapabilityId::HW_EMIT`]; the kernel settles the caller's own
/// matched node only, and a caller with none fails closed.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 0-or-`-errno` encoding.
pub fn hw_node_settle() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_HW_EMIT` and resolves the caller's own matched node on the far side
    // of the trap. The call takes no arguments and no memory operand.
    let ret = unsafe { raw_syscall(NUM_HW_NODE_SETTLE, [0, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Mark the calling driver's own node a key source
/// (`SyscallNumber::HW_NODE_KEY_SOURCE`), returning the raw signed register:
/// `0` once recorded, else `-errno`.
///
/// A keyboard's driver calls this once its device's key presses reach the
/// seat, so a boot waiting for a keyboard knows a key can now arrive. Gated by
/// [`tairix_abi::CapabilityId::INPUT_INJECT`]; the kernel marks the caller's
/// own matched node only, a caller with none fails closed, and the mark ends
/// with the driver.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 0-or-`-errno` encoding.
pub fn hw_node_key_source() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `CAP_INPUT_INJECT` and resolves the caller's own matched node on the far
    // side of the trap. The call takes no arguments and no memory operand.
    let ret = unsafe { raw_syscall(NUM_HW_NODE_KEY_SOURCE, [0, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Host the kernel's framebuffer console on the caller's display at `width`
/// × `height` (`SyscallNumber::CONSOLE_ADOPT`), on memory the kernel carves
/// under the caller's `Dma` grant `handle` for a device driving `reach`
/// address bits, answering where the device reaches it.
///
/// Gated by [`tairix_abi::CapabilityId::MEM_DMA`]; the kernel answers only the
/// driver of a node discovery marked [`tairix_abi::HwProperty::ConsoleHost`].
/// A console the firmware lit a screen for moves once the boot has handed it
/// on, and the call waits until then. Another call at the same mode answers
/// the same memory.
///
/// # Errors
///
/// `PermissionDenied` for any other caller, `Busy` at another mode than the
/// one hosted, `NotFound` with no console to host, `LengthOutOfRange` for a
/// mode no glyph fits, `OutOfRange` or `OutOfMemory` with no memory the
/// device reaches, or a refused record.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding.
pub fn console_adopt(
    handle: u64,
    width: u32,
    height: u32,
    reach: DmaReach,
) -> Result<tairix_abi::driver::display::HostedConsole, Errno> {
    let mut buf = [0u8; tairix_abi::driver::display::HostedConsole::WIRE_LEN];
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing it,
    // and `buf` is a live local array for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_CONSOLE_ADOPT,
            [
                handle,
                u64::from(width),
                u64::from(height),
                u64::from(reach.bits()),
                ptr,
                buf.len() as u64,
            ],
        )
    } as i64;
    let written = usize::try_from(ret).map_err(|_| Errno::from_syscall(ret))?;
    tairix_abi::driver::display::HostedConsole::from_bytes(
        buf.get(..written).ok_or(Errno::BadMagic)?,
    )
}

/// The rows the hosted console painted since the last call
/// (`SyscallNumber::CONSOLE_DAMAGE`), as one rectangle, or `None` when none
/// are owed.
///
/// # Errors
///
/// `PermissionDenied` for any caller but the driver instance the console is
/// hosted for, or a refused record.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding.
pub fn console_damage() -> Result<Option<tairix_abi::driver::display::DamageRect>, Errno> {
    let mut buf = [0u8; tairix_abi::driver::display::DamageRect::WIRE_LEN];
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing it,
    // and `buf` is a live local array for the duration of the call.
    let ret =
        unsafe { raw_syscall(NUM_CONSOLE_DAMAGE, [ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    match usize::try_from(ret).map_err(|_| Errno::from_syscall(ret))? {
        0 => Ok(None),
        written => tairix_abi::driver::display::DamageRect::from_bytes(
            buf.get(..written).ok_or(Errno::BadMagic)?,
        )
        .map(Some),
    }
}

/// Give back the memory the console is hosted on
/// (`SyscallNumber::CONSOLE_RELINQUISH`): the caller vouches that its device
/// no longer reads it. The console keeps its text and paints nothing until it
/// is adopted again.
///
/// # Errors
///
/// `PermissionDenied` for any caller but the live driver of the hosting node,
/// `NotFound` with nothing hosted on its node.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 0-or-`-errno` encoding.
pub fn console_relinquish() -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the call takes no
    // arguments and no memory operand.
    let ret = unsafe { raw_syscall(NUM_CONSOLE_RELINQUISH, [0; 6]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Yield the calling task's CPU back to the scheduler (`SyscallNumber::YIELD`).
///
/// A reschedule point: the kernel suspends the caller and requeues it, so the
/// scheduling policy may run a task that is due the CPU first, and returns
/// here when the caller is next dispatched — at once, when the caller is
/// still the task most due it. It is a hint, never a hand-off: a program that
/// waits for a sibling blocks on what it waits for rather than yielding in a
/// loop. It requires no capability, takes no arguments, and returns nothing
/// (`abi-v1` `yield` is `() -> ()`).
pub fn yield_now() {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `yield` takes
    // no arguments and no memory operand, so all six argument registers are
    // zero; the kernel ignores its return value.
    unsafe {
        let _ = raw_syscall(NUM_YIELD, [0, 0, 0, 0, 0, 0]);
    }
}

/// Read the kernel monotonic clock, in nanoseconds
/// (`SyscallNumber::CLOCK_GET`).
///
/// Returns a monotonically non-decreasing nanosecond reading from a clock
/// whose epoch is unspecified — only differences between readings are
/// meaningful. It requires no capability (`clock_get` is callable by every
/// task); a caller without [`CapabilityId::TIME_HIRES`] reads it floored to
/// [`tairix_abi::time::COARSE_CLOCK_GRANULARITY_NS`] (one microsecond), since
/// a sub-microsecond timer is a side-channel primitive the kernel withholds
/// from untrusted callers. The wrapper performs no
/// coarsening of its own — the value it returns is exactly what the kernel
/// handed back.
///
/// [`CapabilityId::TIME_HIRES`]: tairix_abi::CapabilityId::TIME_HIRES
#[must_use]
pub fn clock_get() -> u64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `clock_get`
    // takes no arguments and no memory operand, so all six argument registers
    // are zero; its result is the `U64` nanosecond reading.
    unsafe { raw_syscall(NUM_CLOCK_GET, [0, 0, 0, 0, 0, 0]) }
}

/// Declare this thread's interactive frame budget, in nanoseconds
/// (`SyscallNumber::LATENCY_WATCH`).
///
/// An interactive surface calls this once, before its event loop, with
/// [`DEFAULT_FRAME_BUDGET_NS`](tairix_abi::latency::DEFAULT_FRAME_BUDGET_NS).
/// The kernel then measures each span from the return of an event wait to
/// the next one, and reports an overrun naming the syscall that spent the
/// budget and the user code that stalled — a diagnosis the loop cannot make
/// for itself, because by the time it observes the cost the stack that
/// caused it has unwound.
///
/// Returns the budget actually armed: the value clamped up to the kernel's
/// armable floor, or `0` on an image that compiles the diagnostics out.
/// Zero is an answer, not a failure — the facility is a developer aid, so a
/// surface neither branches on the image it runs in nor reports anything to
/// the user. It requires no capability: a thread describes only its own
/// responsiveness obligation, and the call reaches no other thread.
///
/// [`tairix_abi::latency::BUDGET_DISARM`] disarms the watch.
#[must_use]
pub fn latency_watch(budget_ns: u64) -> u64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `latency_watch` takes one
    // by-value budget and no memory operand, so the remaining argument
    // registers are zero; its result is the armed budget.
    unsafe { raw_syscall(NUM_LATENCY_WATCH, [budget_ns, 0, 0, 0, 0, 0]) }
}

/// Read the operator's one-boot login choice
/// (`SyscallNumber::BOOT_SESSION_GET`).
///
/// Reports what the operator asked for at the pre-boot Supervisor's
/// `continue text` / `continue gui`, or [`BootSession::Unset`] when this boot
/// made no choice — in which case the stored login-type default decides. It
/// requires no capability: the choice names no account, grants no authority,
/// and reveals no secret.
///
/// Fails closed: a value the kernel returns that is not a known session (an
/// error, or a discriminant this ABI does not define) reads as
/// [`BootSession::Unset`], so an unreadable answer defers to the stored
/// default rather than forcing a session.
#[must_use]
pub fn boot_session() -> BootSession {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `boot_session_get` takes no
    // arguments and no memory operand, so all six argument registers are
    // zero; its result is the `U64` session discriminant.
    let raw = unsafe { raw_syscall(NUM_BOOT_SESSION_GET, [0, 0, 0, 0, 0, 0]) };
    BootSession::from_u64(raw).unwrap_or_default()
}

/// Park, off-CPU, until `now()` reaches `deadline_ns`.
///
/// Between clock reads it blocks through `park`, a timed park for the
/// remaining nanoseconds, so a spurious early wake parks again for the
/// remainder; a deadline already in the past returns without parking. `park`
/// answering `false` ends the wait early, for a park that can no longer
/// block. The seams keep the loop host-testable against a deterministic
/// clock.
fn park_until_ns(
    deadline_ns: u64,
    mut now: impl FnMut() -> u64,
    mut park: impl FnMut(u64) -> bool,
) {
    loop {
        let reading = now();
        if reading >= deadline_ns || !park(deadline_ns - reading) {
            return;
        }
    }
}

/// Park, off the CPU, for at least `duration_ns` nanoseconds.
///
/// The runtime's one timed park, and the timed counterpart of
/// [`park_forever`]: a futex wait on a word nothing wakes, so the kernel's
/// one-shot timer wakes the task — no yield loop, no periodic wakes, and no
/// kernel object a limit could refuse. A zero duration returns without
/// parking. Anything that already holds a nanosecond span — an animation's
/// next frame, a timed retry, [`ClockDelay`]'s `delay_us` — waits here.
pub fn park_ns(duration_ns: u64) {
    let deadline = clock_get().saturating_add(duration_ns);
    let word = AtomicU32::new(0);
    park_until_ns(deadline, clock_get, |remaining_ns| {
        let ret = futex_wait(&word, 0, remaining_ns);
        // The timeout, or a stray wake of this address, parks again; any
        // refusal — the thread being torn down — would only repeat at once.
        ret == 0 || Errno::try_from_syscall(ret) == Some(Errno::TimedOut)
    });
}

/// The userland [`Delay`](tairix_abi::Delay) implementation: timed waits and
/// a monotonic clock backed by the [`clock_get`] syscall.
///
/// A driver process (or any program) that must honour a hardware-dictated
/// settle window — a PCIe link train, a USB hub power-on-good / reset-recovery
/// window — hands one of these to the bring-up code that takes a
/// [`Delay`](tairix_abi::Delay). It lives here, in the one userland runtime,
/// so every driver process shares a single clock-backed `Delay` rather than
/// each rolling its own over [`clock_get`].
///
/// The wait genuinely sleeps: [`delay_us`](tairix_abi::Delay::delay_us) is
/// [`park_ns`] over the microsecond window, so the task blocks off the CPU
/// rather than yielding in a loop. It carries no authority — `clock_get`
/// and the wait-set need no capability — and holds no state, so it is
/// `Copy` and trivially shareable.
///
/// It is also the userland
/// [`MonotonicClock`](tairix_abi::time::MonotonicClock): both seams read the
/// same `clock_get`, so a program that measures elapsed time and one that
/// waits for it cannot disagree about what "now" is. The nanosecond reading
/// is the unrounded one, because a caller that wanted microseconds asked for
/// them.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClockDelay;

impl ClockDelay {
    /// A new clock-backed delay. Equivalent to [`ClockDelay::default`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl tairix_abi::time::MonotonicClock for ClockDelay {
    fn now_ns(&self) -> u64 {
        clock_get()
    }
}

impl tairix_abi::Delay for ClockDelay {
    fn delay_us(&self, us: u32) {
        park_ns(u64::from(us).saturating_mul(tairix_abi::time::NANOS_PER_MICRO));
    }

    fn now_us(&self) -> u64 {
        // Floor the nanosecond reading to whole microseconds, matching the
        // microsecond resolution the `Delay` contract specifies; integer
        // division never exceeds the true reading, so the sequence stays
        // monotonically non-decreasing.
        clock_get() / tairix_abi::time::NANOS_PER_MICRO
    }
}

/// Spawn the embedded program registered under the absolute `path` as a
/// new, concurrently runnable process, returning its PID
/// (`SyscallNumber::SPAWN`, `plans/SPAWN.md` SP3).
///
/// Requires `CAP_PROC_SPAWN`; the kernel validates the capability and the
/// `(path, len)` pair against the caller's address space before reading it,
/// resolves the path against the kernel's embedded-program registry, builds
/// the child a fresh hardware-isolated address space, and admits it
/// **Ready** — the caller keeps running (a true concurrent spawn, not an
/// `exec`-style hand-off).
///
/// The child's standard streams attach to the **caller's own** console
/// ([`tairix_abi::CONSOLE_INHERIT`]): a spawned session
/// member (login's shell, a shell's job) stays on the console its parent
/// was driving. To start a process on a *different* installed console, as
/// another account, or in a session of its own, use [`spawn_in`].
///
/// The kernel encodes the result as a signed register following the
/// standard `abi-v1` convention: a non-negative value is the new PID, and a
/// negative value is `-errno` (recover the [`tairix_abi::Errno`]
/// discriminant as `-ret`). The wrapper surfaces that raw signed value so
/// the caller decides how to react to a failed spawn — it adds no authority
/// and hides no error.
#[must_use]
pub fn spawn(path: &[u8]) -> i64 {
    // Inherit both the caller's console and its attested credential: a
    // spawned session member runs as the same user, on the same console, as
    // its parent. No startup-strings block: the child receives its
    // registered default arguments and an empty environment.
    spawn_raw(path, CONSOLE_INHERIT, SPAWN_UID_INHERIT, &[])
}

/// Spawn the embedded program at `path` handing the child the argument
/// vector `args` and environment `env` the caller chose
/// (`SyscallNumber::SPAWN`, `plans/APPS.md` §8 — the shell's launch form).
///
/// The strings are encoded into one `tairix_abi::process` startup-vector
/// block (the `PSV1` format the kernel writes into the child's image) and
/// handed to the kernel, which bounds, stages, and re-validates the block
/// before building the child's own copy — the strings are data and carry
/// no authority, and the kernel mints the child's stack canary itself.
/// Passing empty `args` and `env` is a deliberate choice: the child then
/// starts with an empty argument vector and environment, unlike [`spawn`],
/// whose child receives the program's registered default arguments.
/// Environment entries follow the conventional `NAME=value` byte spelling
/// ([`env_var`] splits at the first `=`).
///
/// `console` is [`tairix_abi::CONSOLE_INHERIT`] or an installed console
/// index; `target_uid` is [`tairix_abi::SPAWN_UID_INHERIT`] or a concrete
/// uid to switch to (kernel-gated on `CAP_SPAWN_AS_USER`), exactly as in a
/// [`tairix_abi::SpawnAttach`] block. Over-long or over-many strings fail
/// closed with `-errno` from the shared encoder before the kernel is ever
/// entered.
#[must_use]
pub fn spawn_with(
    path: &[u8],
    console: u64,
    target_uid: u32,
    args: &[&[u8]],
    env: &[&[u8]],
) -> i64 {
    match start_block(args, env) {
        Ok(block) => spawn_raw(path, console, target_uid, &block),
        Err(err) => err.to_syscall(),
    }
}

/// The process-start block carrying `args` and `env`.
fn start_block(args: &[&[u8]], env: &[&[u8]]) -> Result<alloc::vec::Vec<u8>, Errno> {
    let len = tairix_abi::process_start_encoded_len(args, env)?;
    let mut block = tairix_util::fallible::zeroed(len).ok_or(Errno::OutOfMemory)?;
    // The facts are the kernel's to mint for the child, so the block carries
    // none.
    tairix_abi::process_start_write_into(&mut block, args, env, &tairix_abi::StartFacts::UNSET)?;
    Ok(block)
}

/// Spawn the embedded program at `path` with an explicit
/// [`tairix_abi::SpawnAttach`]
/// block — the child's credential, base console, and per-descriptor wires
/// — plus the argument vector and environment the caller chose
/// (`SyscallNumber::SPAWN`, `plans/SPAWN.md` SP10: the shell's redirection
/// and pipeline launch form).
///
/// The attach block wires the child's fd 0–3 onto pre-opened descriptors
/// of the **caller's own** open table — files ([`fs_open`]), resources
/// ([`resource_open`]), or pipe ends ([`pipe_create`]) — each owner-checked
/// kernel-side before any child state exists; a forged or wrong-direction
/// handle refuses the spawn whole. The strings travel exactly as in
/// [`spawn_with`].
#[must_use]
pub fn spawn_attached(
    path: &[u8],
    attach: &tairix_abi::SpawnAttach,
    args: &[&[u8]],
    env: &[&[u8]],
) -> i64 {
    match start_block(args, env) {
        Ok(block) => spawn_encoded(path, &attach.to_le_bytes(), &block),
        Err(err) => err.to_syscall(),
    }
}

/// [`spawn_attached`] with the child started in `working_directory`,
/// resolved as the child from this process's working directory: a spawner may
/// start a child where only the child may go, as login starts a session in a
/// home its own identity cannot enter. A directory the child may not search
/// refuses the spawn with the resolution's error.
#[must_use]
pub fn spawn_attached_in(
    path: &[u8],
    attach: &tairix_abi::SpawnAttach,
    working_directory: &[u8],
    args: &[&[u8]],
    env: &[&[u8]],
) -> i64 {
    match in_directory(attach, working_directory) {
        Some(attach) => spawn_attached(path, &attach, args, env),
        None => Errno::LengthOutOfRange.to_syscall(),
    }
}

/// `attach` naming `working_directory` from the working directory, or `None`
/// for a path too long to name.
fn in_directory(
    attach: &tairix_abi::SpawnAttach,
    working_directory: &[u8],
) -> Option<tairix_abi::SpawnAttach> {
    let len = u32::try_from(working_directory.len()).ok()?;
    Some(tairix_abi::SpawnAttach {
        working_directory: Some(PathAt {
            dirfd: FD_CWD,
            len,
            path: address(working_directory),
        }),
        ..*attach
    })
}

/// The console-and-credential spawn [`spawn`] and [`spawn_with`] issue, in
/// an otherwise all-`Inherit` attach block.
///
/// `console` is [`tairix_abi::CONSOLE_INHERIT`] or an installed console index;
/// `target_uid` is [`tairix_abi::SPAWN_UID_INHERIT`] or a uid to switch to
/// (kernel-gated on `CAP_SPAWN_AS_USER`). An empty `strings` slice carries no
/// startup block, so the child receives its registered default arguments.
/// The result is the new PID, or `-errno`.
#[must_use]
fn spawn_raw(path: &[u8], console: u64, target_uid: u32, strings: &[u8]) -> i64 {
    let attach = tairix_abi::SpawnAttach {
        target_uid,
        console,
        ..tairix_abi::SpawnAttach::INHERIT
    };
    spawn_encoded(path, &attach.to_le_bytes(), strings)
}

/// The one raw `SyscallNumber::SPAWN` call site: `(path, attach, strings)`
/// marshalled into the six ABI registers.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 spawn-result encoding (PID ≥ 0, else -errno).
fn spawn_encoded(path: &[u8], attach: &[u8], strings: &[u8]) -> i64 {
    let ptr = path.as_ptr() as usize as u64;
    let (strings_ptr, strings_len) = if strings.is_empty() {
        (0, 0)
    } else {
        (strings.as_ptr() as usize as u64, strings.len() as u64)
    };
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // `(path, len)`, `(attach, attach_len)`, and `(strings, strings_len)`
    // against the caller's address space before touching them, as it does
    // the working directory a `PathAt` inside `attach` may name. All three
    // slices, and any path that record names, are live shared memory for the
    // duration of the call, so each `(ptr, len)` pair denotes readable bytes.
    let ret = unsafe {
        raw_syscall(
            NUM_SPAWN,
            [
                ptr,
                path.len() as u64,
                attach.as_ptr() as usize as u64,
                attach.len() as u64,
                strings_ptr,
                strings_len,
            ],
        )
    };
    ret as i64
}

/// Create a pipe — a bounded, kernel-buffered unidirectional byte stream —
/// returning `(read_fd, write_fd)`, two descriptors of the calling
/// process's **own** open table (`SyscallNumber::PIPE_CREATE`,
/// `plans/SPAWN.md` SP10).
///
/// The ends are read/written through [`fs_read`] / [`fs_write`] (a pipe
/// ignores the file offset) and closed through [`fs_close`]. A read on an
/// empty pipe blocks until bytes arrive or every write end is closed (then
/// end-of-stream, `0`); a write to a full pipe blocks until space frees,
/// and a write with no reader left fails with
/// [`tairix_abi::Errno::BrokenPipe`]. An end is handed to a spawned child
/// through a [`tairix_abi::FdWire::Handle`] wire in [`spawn_attached`]'s
/// attach block, or to a live process through [`fd_grant`]. Unprivileged: the
/// pipe is made in the caller's own table alone.
///
/// # Errors
///
/// The raw negative `-errno` register on refusal (recover the
/// [`tairix_abi::Errno`] as `-ret`).
pub fn pipe_create() -> Result<(u32, u32), i64> {
    let mut fds = [0u32; 2];
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the out-pointer against the caller's address space before writing
    // the two descriptors. `fds` is live exclusive memory for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_PIPE_CREATE,
            [fds.as_mut_ptr() as usize as u64, 0, 0, 0, 0, 0],
        )
    };
    #[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno encoding.
    let signed = ret as i64;
    if signed < 0 {
        return Err(signed);
    }
    Ok((fds[0], fds[1]))
}

/// Spawn `path` with `args` over a fresh pipe pair — its fd 0 the read end
/// of a request pipe, its fd 1 the write end of a reply pipe, its attach block
/// built by `attach` from that wiring — returning the parent's
/// `(pid, request write end, reply read end)`.
///
/// The one place a child is spawned over a pipe pair of its own, whatever its
/// shape: a sandboxed parser, a drawing saver, a component its spawner speaks a
/// protocol to, or an elevated program the login broker hands to its
/// requester. The parent's copies of the child's two ends are closed whatever
/// the spawn's outcome, so a dead child reads as end-of-stream rather than
/// idling on a dangling write end, and a refusal leaves no end open.
///
/// # Errors
///
/// The pipes' or the spawn's typed refusal.
pub fn spawn_piped<A>(path: &[u8], args: &[&[u8]], attach: A) -> Result<(i64, u32, u32), Errno>
where
    A: FnOnce([tairix_abi::FdWire; tairix_abi::STD_STREAM_COUNT]) -> tairix_abi::SpawnAttach,
{
    // Request pipe: parent writes, child fd 0 reads.
    let (request_read, request_write) = pipe_create().map_err(Errno::from_syscall)?;
    // Reply pipe: child fd 1 writes, parent reads.
    let (reply_read, reply_write) = match pipe_create() {
        Ok(pair) => pair,
        Err(ret) => {
            let _ = fs_close(request_read);
            let _ = fs_close(request_write);
            return Err(Errno::from_syscall(ret));
        }
    };
    let mut wires = [tairix_abi::FdWire::Closed; tairix_abi::STD_STREAM_COUNT];
    wires[STDIN as usize] = tairix_abi::FdWire::Handle(request_read);
    wires[tairix_abi::STDOUT as usize] = tairix_abi::FdWire::Handle(reply_write);
    let pid = spawn_attached(path, &attach(wires), args, &[]);
    // The child holds counted clones of its two wired ends.
    let _ = fs_close(request_read);
    let _ = fs_close(reply_write);
    if pid < 0 {
        let _ = fs_close(request_write);
        let _ = fs_close(reply_read);
        return Err(Errno::from_syscall(pid));
    }
    Ok((pid, request_write, reply_read))
}

/// Create a pseudo-terminal — one kernel object joining a **master** end
/// and a **slave** end whose slave carries a console-class line discipline
/// — returning `(master_fd, slave_fd)`, two descriptors of the calling
/// process's **own** open table, at the initial geometry `rows`×`cols`
/// (`SyscallNumber::PTY_CREATE`, `plans/PTY.md`).
///
/// The graphical terminal hosts its shell over a pty instead of two raw
/// pipes, so the shell sees a real tty: local echo, canonical line editing,
/// `Ctrl-C`/`Ctrl-Z` job control, the raw/cooked/secret mode switch, a
/// queryable window size, and `ONLCR` newline cooking. Both ends are opened
/// read/write and served by [`fs_read`] / [`fs_write`] (a pty ignores the
/// file offset) and closed through [`fs_close`]; a read on an empty ring
/// blocks until bytes arrive or the peer closes, and a write with no peer
/// left fails with [`tairix_abi::Errno::BrokenPipe`]. The slave is handed to
/// a spawned shell through a [`tairix_abi::FdWire::Handle`] wire in
/// [`spawn_attached`]'s attach block. Unprivileged: a pty reaches only the
/// caller's own table.
///
/// # Errors
///
/// The raw negative `-errno` register on refusal (recover the
/// [`tairix_abi::Errno`] as `-ret`): a zero or oversized `rows`/`cols` is
/// [`tairix_abi::Errno::OutOfRange`].
pub fn pty_create(rows: u16, cols: u16) -> Result<(u32, u32), i64> {
    let mut fds = [0u32; 2];
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the out-pointer against the caller's address space before writing
    // the two descriptors. `fds` is live exclusive memory for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_PTY_CREATE,
            [
                fds.as_mut_ptr() as usize as u64,
                u64::from(rows),
                u64::from(cols),
                0,
                0,
                0,
            ],
        )
    };
    #[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno encoding.
    let signed = ret as i64;
    if signed < 0 {
        return Err(signed);
    }
    Ok((fds[0], fds[1]))
}

/// Set the character-cell geometry of the pseudo-terminal `master_fd` is the
/// **master** end of, to `rows`×`cols` (`SyscallNumber::PTY_SET_SIZE`,
/// `plans/PTY.md`).
///
/// The graphical terminal's window-resize path — the tty `TIOCSWINSZ`
/// analogue: when the user drag-resizes the terminal window the emulator
/// recomputes the new character grid and calls this so the shared window size
/// both pty ends observe ([`terminal_size`]) tracks the real window, and the
/// shell's prompt sizing and any full-screen program re-lay-out. Unprivileged:
/// it reaches only the caller's own pty.
///
/// # Errors
///
/// The raw negative `-errno` register on refusal (recover the
/// [`tairix_abi::Errno`] as `-ret`): a zero or oversized `rows`/`cols` is
/// [`tairix_abi::Errno::OutOfRange`], and an `fd` that is not a pty **master**
/// of the caller is [`tairix_abi::Errno::NotFound`].
pub fn pty_set_size(master_fd: u32, rows: u16, cols: u16) -> Result<(), i64> {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates the descriptor and geometry before
    // touching any state.
    let ret = unsafe {
        raw_syscall(
            NUM_PTY_SET_SIZE,
            [
                u64::from(master_fd),
                u64::from(rows),
                u64::from(cols),
                0,
                0,
                0,
            ],
        )
    };
    #[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno encoding.
    let signed = ret as i64;
    if signed < 0 {
        return Err(signed);
    }
    Ok(())
}

/// Spawn the program at `path` under the [`tairix_abi::SpawnAttach`] block
/// `attach`, the child receiving its registered default arguments and an
/// empty environment (`SyscallNumber::SPAWN`).
///
/// The form for a spawner that chooses where the child lives but not what it
/// is told: `init` starting a service or a console's login as its own account
/// and session, `login` starting the login screen or an elevated program. A
/// `target_uid` switch requires `CAP_SPAWN_AS_USER` and fails closed with
/// `-errno` (`PermissionDenied`) otherwise, or when it names no account; a
/// console index with no installed console is `-errno` (`NotFound`). A
/// running process can never change its *own* identity (there is no
/// setuid-self).
#[must_use]
pub fn spawn_in(path: &[u8], attach: &tairix_abi::SpawnAttach) -> i64 {
    spawn_encoded(path, &attach.to_le_bytes(), &[])
}

/// Report how many system text consoles are installed
/// (`SyscallNumber::CONSOLE_COUNT`, `plans/PI.md` P11).
///
/// Requires `CAP_CONSOLE_WRITE`. The count is the index space a
/// [`tairix_abi::SpawnAttach`] block's `console` selects from; PID 1 `init` uses it
/// to start one login session per discovered console. The kernel encodes
/// the result as a signed register: a non-negative value is the count,
/// a negative value is `-errno` (the wrapper surfaces it verbatim).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
pub fn console_count() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointers and the kernel validates the capability before any state
    // is touched.
    let ret = unsafe { raw_syscall(NUM_CONSOLE_COUNT, [0, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Map `len` bytes of fresh, zeroed anonymous `RW` memory into the calling
/// process's **own** address space (`SyscallNumber::MEM_MAP`,
/// `plans/SPAWN.md` SP5).
///
/// `flags` ([`MapFlags`]) selects placement: with [`MapFlags::FIXED`] the
/// kernel maps the region at exactly `addr_hint` (page-aligned, a free
/// range) or fails closed; otherwise `addr_hint` is advisory and `0` means
/// "kernel chooses". The region is zeroed before it is visible and is never
/// executable (W^X); mapping one's own isolated space
/// grants no further authority, so no capability is required.
///
/// The kernel encodes the result as a signed register following the
/// standard `abi-v1` convention: a non-negative value is the base address
/// of the new region, and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`) — a frame exhaustion is
/// reported as [`tairix_abi::Errno::OutOfMemory`] (deterministic OOM, never a panic). The wrapper surfaces that raw signed
/// value so the caller decides how to react; it adds no authority and hides
/// no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 mem_map-result encoding (base ≥ 0, else -errno).
pub fn mem_map(len: usize, flags: MapFlags, addr_hint: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `mem_map`
    // dereferences no user pointer; it maps the region into the caller's own
    // space and returns its base, so no memory operand is passed.
    let ret = unsafe {
        raw_syscall(
            NUM_MEM_MAP,
            [len as u64, u64::from(flags.bits()), addr_hint, 0, 0, 0],
        )
    };
    ret as i64
}

/// Release the region of `len` bytes based at `base` previously returned by
/// [`mem_map`] from the calling process's own address space
/// (`SyscallNumber::MEM_UNMAP`, `plans/SPAWN.md` SP5).
///
/// The kernel zeroes the frames it reclaims (secret hygiene) and fails closed
/// unless every page of `(base, len)` is anonymous memory the caller mapped,
/// or all of it code installed into the caller ([`code_install`]). Returns
/// `0` on success or `-errno`
/// (recover the [`tairix_abi::Errno`] discriminant as `-ret`), following the
/// standard `abi-v1` signed-result convention; the wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 mem_unmap-result encoding (0, else -errno).
pub fn mem_unmap(base: u64, len: usize) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(base, len)` range against the caller's own address space before
    // unmapping it. No user pointer is dereferenced.
    let ret = unsafe { raw_syscall(NUM_MEM_UNMAP, [base, len as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// Mark the calling process's entire anonymous memory — current and
/// future — as pinned: ineligible for the compressed `ramzip` tier and any
/// future lower swap tier (`SyscallNumber::MEM_PIN`,
/// `plans/STRESSTEST.md` ST2). Once pinned, the process's heap also gives
/// back no page it has mapped until [`mem_unpin`].
///
/// Gated by `CAP_MEM_PIN` and bounded by the caller's effective
/// `pinned-memory-bytes` limit; both refusals surface as `-errno`
/// (`PermissionDenied` / `OutOfRange`) so the caller can report the
/// refusal and continue unpinned — for a monitor or load controller the
/// pin is incidental, never fatal. Returns `0` on success (already pinned
/// is success), following the standard `abi-v1` signed-result convention;
/// the wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn mem_pin() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel checks
    // the capability and the pinned-memory bound on the far side of the
    // trap. No user pointer is passed.
    let ret = unsafe { raw_syscall(NUM_MEM_PIN, [0; 6]) };
    // Gated exactly as the module is: a plain host build has no process heap.
    #[cfg(any(rt_native, test))]
    if ret == 0 {
        heap::hold_mapped(true);
    }
    ret as i64
}

/// Create a second thread of execution inside the calling process's own
/// address space (`SyscallNumber::THREAD_CREATE`, `plans/THREADS.md` T3b),
/// returning its thread id or `-errno`.
///
/// `entry` is the address the new thread begins executing at and `arg` the
/// value placed in its first-argument register; `stack_len` is the user-stack
/// size to reserve, or [`tairix_abi::THREAD_STACK_DEFAULT`] for the caller's
/// effective `stack-bytes` bound; `tls_base` is the thread's initial thread
/// pointer (`0` for none); `clear_on_exit` is a naturally aligned `u32` in the
/// caller's own memory the kernel zeroes and futex-wakes when this thread
/// dies (`0` for none).
///
/// The **kernel** reserves the thread's stack and the unbacked guard page
/// below it, and releases the whole region when the thread dies — so the
/// runtime owns no stack memory, a stack overrun faults deterministically, and
/// a detached thread cannot leak its stack. Unprivileged: the new thread runs
/// in the caller's own isolated space under the caller's own capability record,
/// so it grants no authority.
///
/// This is the raw marshalling wrapper. [`thread::Thread::spawn`] is the safe
/// surface a program uses: it owns the closure transfer, the join rendezvous,
/// and the thread's own `thread_exit`.
///
/// # Safety
///
/// `entry` must name a function in an executable mapping of this process that
/// obeys the freestanding thread-entry contract: it takes `arg` in the
/// first-argument register and **never returns** (there is no return address to
/// resume — it must end by calling [`thread_exit`] or `exit`). `clear_on_exit`,
/// when non-zero, must remain a live, naturally aligned `u32` this process owns
/// until the thread dies, because the kernel writes it at that moment; freeing
/// it earlier would let the kernel zero four bytes of unrelated memory.
/// `tls_base`, when non-zero, must name readable memory of this process.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 thread_create-result encoding (tid > 0, else -errno).
pub unsafe fn thread_create(
    entry: u64,
    arg: u64,
    stack_len: usize,
    tls_base: u64,
    clear_on_exit: u64,
) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // every argument on the far side of the trap, probing `entry`, `tls_base`,
    // and `clear_on_exit` against this process's own mappings before it admits
    // the thread. The obligations this wrapper's own contract adds are the
    // caller's (an entry that never returns, a clear-on-exit word that outlives
    // the thread).
    let ret = unsafe {
        raw_syscall(
            NUM_THREAD_CREATE,
            [entry, arg, stack_len as u64, tls_base, clear_on_exit, 0],
        )
    };
    ret as i64
}

/// End the calling thread without ending its siblings
/// (`SyscallNumber::THREAD_EXIT`, `plans/THREADS.md` T3b).
///
/// Never returns. The thread's clear-on-exit word is zeroed and futex-woken
/// (releasing a joiner), its stack and per-thread kernel state are released,
/// and it is reaped. The **last** thread of a process to end is a process exit
/// with status `0` — exactly what falling off the end of `main` gives.
///
/// A correct kernel never returns control here; should it nonetheless do so,
/// this must not return to a caller that has no continuation, so it re-issues
/// the call. That is a fail-closed loop over a terminating syscall, not a
/// busy-wait.
pub fn thread_exit() -> ! {
    loop {
        // SAFETY: `raw_syscall` is always safe to invoke — the kernel
        // validates the call on the far side of the trap. `thread_exit` takes
        // no arguments and dereferences no user pointer.
        unsafe {
            let _ = raw_syscall(NUM_THREAD_EXIT, [0; 6]);
        }
    }
}

/// Block until `word` is woken, unless it no longer holds `expected`
/// (`SyscallNumber::FUTEX_WAIT`, `plans/THREADS.md` decision 5).
///
/// `timeout_ns` is a relative timeout, [`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS)
/// for none. Returns `0` when woken, or `-errno`:
/// [`tairix_abi::Errno::WouldBlock`] when the word does not hold `expected`
/// (the caller re-tests and retries — the lost-wake-up race closing, not a
/// failure), [`tairix_abi::Errno::TimedOut`] when the timeout elapses, and
/// [`tairix_abi::Errno::Interrupted`] when the thread is being terminated.
///
/// A wake is **advisory**: the caller always re-tests its own condition, so a
/// spurious wake costs one loop iteration. This is the one blocking primitive
/// [`sync::Mutex`], [`sync::Condvar`], and [`thread::JoinHandle::join`] are
/// built over, which is what keeps an uncontended lock pure user-space atomics.
/// On the host the wait parks on the host's own futex (`tairix_abi_trap::futex`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn futex_wait(word: &AtomicU32, expected: u32, timeout_ns: u64) -> i64 {
    tairix_abi_trap::futex::wait(word, expected, timeout_ns) as i64
}

/// Wake up to `count` threads of the calling process blocked in
/// [`futex_wait`] on `word` (`SyscallNumber::FUTEX_WAKE`), returning how many
/// were woken or `-errno`.
///
/// Waiters are released oldest-first, so a `count` of 1 is a genuine wake-one
/// rather than a thundering herd, and repeated contention cannot move an older
/// waiter behind newer arrivals. [`u32::MAX`] wakes all of them. Waking nobody
/// is success: a waiter that has not parked yet re-tests the word itself. The
/// key is the calling process and the word's address, so a wake can never
/// reach another principal's waiters.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-result encoding (count >= 0, else -errno).
pub fn futex_wake(word: &AtomicU32, count: u32) -> i64 {
    tairix_abi_trap::futex::wake(word, count) as i64
}

/// Clear the calling process's [`mem_pin`] mark, restoring its anonymous
/// memory's eligibility for the swap tiers (`SyscallNumber::MEM_UNPIN`,
/// `plans/STRESSTEST.md` ST2).
///
/// Unprivileged (releasing one's own exemption grants nothing) and
/// idempotent: already unpinned is success. Returns `0` on success or
/// `-errno`, following the standard `abi-v1` signed-result convention;
/// the wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn mem_unpin() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel only
    // clears the caller's own pin mark. No user pointer is passed.
    let ret = unsafe { raw_syscall(NUM_MEM_UNPIN, [0; 6]) };
    // Gated exactly as the module is: a plain host build has no process heap.
    #[cfg(any(rt_native, test))]
    if ret == 0 {
        heap::hold_mapped(false);
    }
    ret as i64
}

/// Operate on the calling process's own signal intake — the fail-closed
/// signal-observation opt-in (`SyscallNumber::SIGNAL_INTAKE`,
/// `plans/STRESSTEST.md` ST3).
///
/// With the intake enabled ([`SignalIntakeOp::Enable`]), a
/// termination-request signal (`Interrupt`/`Terminate`) delivered to the
/// process is recorded as one pending observable event instead of
/// terminating it; the process parks on a wait-set member of kind
/// [`tairix_abi::WaitSourceKind::Signal`] ([`waitset_ctl`], id `0`) and
/// drains with [`SignalIntakeOp::Take`], which returns the drained
/// signal's wire discriminant. `Kill` stays unconditionally fatal, and a
/// second termination request while one is pending undrained escalates to
/// the default terminate path (`^C ^C` still kills). Unprivileged and
/// audited per call.
///
/// Returns the non-negative op result (`0`, or `Take`'s drained
/// discriminant) or `-errno` (recover the [`tairix_abi::Errno`]
/// discriminant as `-ret`): `WouldBlock` for a `Take` with nothing
/// pending or a `Disable` with an undrained observation, `NotFound` for a
/// `Take` without the opt-in. The wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 value-result encoding (≥ 0, else -errno).
pub fn signal_intake(op: SignalIntakeOp) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel
    // validates the op and acts only on the caller's own intake. No user
    // pointer is passed.
    let ret = unsafe { raw_syscall(NUM_SIGNAL_INTAKE, [u64::from(op.as_u32()), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Query whether the calling process's own effective capability set holds
/// `cap` (`SyscallNumber::CAP_QUERY`).
///
/// A pure, unaudited observer, like [`clock_get`]: the kernel consults only
/// the caller's own already-established set (never another principal's) and
/// grants nothing by being asked. Returns `true` when held, `false`
/// otherwise; the wrapper hides no error because the syscall itself has none
/// to report.
#[must_use]
pub fn cap_query(cap: CapabilityId) -> bool {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the capability id and reads only the caller's own effective set on the
    // far side of the trap. No user pointer is passed.
    let ret = unsafe { raw_syscall(NUM_CAP_QUERY, [u64::from(cap.as_u16()), 0, 0, 0, 0, 0]) };
    ret == 1
}

/// Narrow the calling process's own effective capability set to `keep`
/// (`SyscallNumber::CAP_DELEGATE` on itself). A capability outside `keep` is
/// gone for the rest of the process's life: the kernel never widens a set.
///
/// # Errors
///
/// The kernel's refusal: [`Errno::BadAddress`] or a malformed set, which a
/// correct caller never produces.
pub fn cap_narrow(keep: &tairix_caps::CapabilitySet) -> Result<(), Errno> {
    let own = self_origin().map_err(Errno::from_syscall)?.pid();
    let set = keep.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // this frame's `set` array, live across the call and exactly the
    // `CapabilitySet::WIRE_LEN` bytes the kernel copies in.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_CAP_DELEGATE, [own, set.as_ptr() as u64, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Set the calling task's scheduling class — enter (`realtime` true) or
/// leave (false) the strict-priority real-time band
/// (`SyscallNumber::SCHED_SET_REALTIME`, `plans/USB.md`).
///
/// A real-time task is dispatched ahead of every time-shared task on its
/// CPU and is never preempted by one, so a CPU-bound workload cannot delay
/// its wake — the guarantee an interrupt-serving driver needs (the
/// microkernel threaded-IRQ / `SCHED_FIFO` analogue). The whole call is
/// gated by `CAP_SCHED_REALTIME` in both directions; the usual caller
/// elevates itself once at start-up, then blocks on its device IRQ, so
/// every subsequent wake is strict-priority.
///
/// Returns `0` on success (setting the class the task already holds is
/// success) or `-errno` (recover the [`tairix_abi::Errno`] discriminant as
/// `-ret`): `PermissionDenied` without the capability. The wrapper hides no
/// error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn sched_set_realtime(realtime: bool) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel checks the
    // capability and acts only on the caller's own task on the far side of
    // the trap. No user pointer is passed.
    let ret = unsafe { raw_syscall(NUM_SCHED_SET_REALTIME, [u64::from(realtime), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Map `len` bytes of the open file `fd`, starting at the page-aligned
/// file byte `offset`, into the calling process's **own** address space as
/// a demand-paged, read-only private mapping
/// (`SyscallNumber::FILE_MAP` — the `mmap(2)` shape).
///
/// No page is read at call time: the kernel backs each page on first
/// access, so a mapping may exceed RAM by orders of magnitude (a
/// multi-terabyte file is viewed through the pages actually touched). `fd`
/// must be open for reading and filesystem-backed; every demand-paged read
/// is checked as a read through `fd` would be, and the mapping survives a
/// later `fs_close(fd)`. Touching a page wholly
/// at/past end-of-file terminates the process (the `SIGBUS` analogue), so
/// callers bound their accesses by the file size (`fs_stat`). The mapping
/// is never writable and never executable (W^X).
///
/// The kernel encodes the result as a signed register following the
/// standard `abi-v1` convention: a non-negative value is the base address
/// of the new region and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`). The wrapper surfaces
/// that raw signed value; it adds no authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 file_map-result encoding (base ≥ 0, else -errno).
pub fn file_map(fd: u32, offset: u64, len: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `file_map` dereferences no user
    // pointer; it reserves a region in the caller's own space and returns
    // its base, so no memory operand is passed.
    let ret = unsafe { raw_syscall(NUM_FILE_MAP, [u64::from(fd), offset, len, 0, 0, 0]) };
    ret as i64
}

/// Release the whole file mapping of `len` bytes based at `base` previously
/// returned by [`file_map`] from the calling process's own address space
/// (`SyscallNumber::FILE_UNMAP`).
///
/// Only the exact whole region can be released; pages never touched were
/// never backed and cost nothing, and the kernel zeroes the frames it
/// reclaims (secret hygiene). Returns `0` on success or `-errno` (recover
/// the [`tairix_abi::Errno`] discriminant as `-ret`), following the
/// standard `abi-v1` signed-result convention; the wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 file_unmap-result encoding (0, else -errno).
pub fn file_unmap(base: u64, len: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(base, len)` pair against the caller's own recorded mappings
    // before any teardown. No user pointer is dereferenced.
    let ret = unsafe { raw_syscall(NUM_FILE_UNMAP, [base, len, 0, 0, 0, 0]) };
    ret as i64
}

/// Attach a filesystem driver to a runtime block source and publish the
/// volume's root (`SyscallNumber::VOLUME_ATTACH`, `plans/DEVICES.md` D3b).
///
/// `request` is an encoded [`tairix_abi::volume::VolumeAttachRequest`]
/// naming the block-service endpoint + shared data window the caller holds
/// as grants, the probed partition extent, the filesystem type, and the
/// catalog name. Requires `CAP_FS_MOUNT`; the kernel re-validates every
/// field against live state and fails closed. Returns `0` on success or
/// `-errno` (recover the [`tairix_abi::Errno`] discriminant as `-ret`):
/// `AlreadyExists` when the catalog name is taken, which another name may
/// answer, and `Busy` when the volume is attached already, which none will.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn volume_attach(request: &[u8]) -> i64 {
    let ptr = request.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before
    // reading it. `request` is a live shared `&[u8]` for the duration of
    // the call.
    let ret = unsafe { raw_syscall(NUM_VOLUME_ATTACH, [ptr, request.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// What a [`volume_detach`] did with the volume.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Detached {
    /// Taken down.
    Gone,
    /// Left as it is, an idle detach finding it still in use.
    LeftInUse,
}

/// Detach a runtime-attached volume as `request` asks: flush it, retract its
/// mount, and unpublish its root (`SyscallNumber::VOLUME_DETACH`,
/// `plans/DEVICES.md` D3b).
///
/// The user who attached a disk image or a network share may detach it; any
/// other volume needs `CAP_FS_MOUNT`, and only a runtime-attached volume can
/// be detached. A plain detach fails closed rather than discarding
/// uncommitted data; a force detach retracts the volume anyway, deliberately
/// discarding the retained set with its own audit event; a lost detach forces
/// only a volume recorded lost, and an idle one leaves a volume still in use
/// as it is.
///
/// # Errors
///
/// Each refusal
/// [`VolumeDetachRequest`](tairix_abi::volume::VolumeDetachRequest) lists,
/// and [`Errno::OutOfRange`] for the all-zero identity no volume has.
pub fn volume_detach(request: &tairix_abi::volume::VolumeDetachRequest) -> Result<Detached, Errno> {
    let mut frame = [0u8; tairix_abi::volume::VOLUME_DETACH_LEN];
    let len = request.encode(&mut frame)?;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before
    // reading it. `frame` is a live local for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_VOLUME_DETACH,
            [frame.as_ptr() as u64, len as u64, 0, 0, 0, 0],
        )
    };
    match ret {
        0 => Ok(Detached::Gone),
        tairix_abi::volume::VOLUME_LEFT_IN_USE => Ok(Detached::LeftInUse),
        #[allow(clippy::cast_possible_wrap)] // The kernel's `-errno` encoding fits an i64.
        err => Err(Errno::from_syscall(err as i64)),
    }
}

/// Title a published volume: write the label its filesystem records
/// (`SyscallNumber::VOLUME_RETITLE`, `plans/DISK-IMAGES.md` DI23).
///
/// `request` is an encoded [`tairix_abi::volume::VolumeRetitleRequest`]. Only
/// the user a disk image's volume was attached for may retitle it. Returns
/// `0` on success or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn volume_retitle(request: &[u8]) -> i64 {
    let ptr = request.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before
    // reading it. `request` is a live shared `&[u8]` for the duration of
    // the call.
    let ret = unsafe { raw_syscall(NUM_VOLUME_RETITLE, [ptr, request.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// Answer for the writes held for a re-inserted volume whose device could not
/// prove its medium (`SyscallNumber::VOLUME_REPLAY`,
/// `docs/src/filesystem/drives.md` §8).
///
/// `request` is an encoded [`tairix_abi::volume::VolumeReplayRequest`]. The
/// mount authority answers for any such volume, the process holding the seat
/// for a removable one. Returns `0` on success or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn volume_replay(request: &[u8]) -> i64 {
    let ptr = request.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before
    // reading it. `request` is a live shared `&[u8]` for the duration of
    // the call.
    let ret = unsafe { raw_syscall(NUM_VOLUME_REPLAY, [ptr, request.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// A syscall's `0`-or-`-errno` answer as a result.
pub(crate) fn status(ret: i64) -> Result<(), Errno> {
    if ret == 0 {
        Ok(())
    } else {
        Err(Errno::from_syscall(ret))
    }
}

/// Read whole blocks from `lba` of the volume this filesystem driver serves
/// into `buf` (`SyscallNumber::VOLUME_READ`, `plans/FSSERVE.md` §4).
///
/// # Errors
///
/// The kernel's refusal: no grant covering `volume`, a length that is not
/// whole blocks or runs past the volume, the volume gone, or the device's
/// own error.
pub fn volume_read(volume: u64, lba: u64, buf: &mut [u8]) -> Result<(), Errno> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before writing
    // it. `buf` is a live exclusive `&mut [u8]` for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_VOLUME_READ, [volume, lba, ptr, buf.len() as u64, 0, 0]) };
    #[allow(clippy::cast_possible_wrap)] // The kernel's errno-result encoding.
    status(ret as i64)
}

/// Write whole blocks from `buf` to `lba` of the volume this filesystem
/// driver serves (`SyscallNumber::VOLUME_WRITE`).
///
/// # Errors
///
/// As [`volume_read`], and [`Errno::ReadOnly`] for a volume that may not be
/// written.
pub fn volume_write(volume: u64, lba: u64, buf: &[u8]) -> Result<(), Errno> {
    let ptr = buf.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before reading
    // it. `buf` is a live shared `&[u8]` for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_VOLUME_WRITE, [volume, lba, ptr, buf.len() as u64, 0, 0]) };
    #[allow(clippy::cast_possible_wrap)] // The kernel's errno-result encoding.
    status(ret as i64)
}

/// Read up to `buf.len()` bytes at `offset` of region `region` of the archive
/// attachment this filesystem driver serves (`SyscallNumber::ARCHIVE_READ`,
/// `plans/ARCHIVES.md` §2), answering how many it read: fewer only where the
/// region ends.
///
/// # Errors
///
/// The kernel's refusal: no grant covering `volume`, a volume that is no
/// archive, a region it does not have, a length past
/// [`VOLUME_IO_MAX`](tairix_abi::volume::VOLUME_IO_MAX), the volume gone,
/// or the file's own error.
pub fn archive_read(volume: u64, region: u8, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: as `volume_read`: the kernel validates the `(ptr, len)` pair
    // before writing it, and `buf` is a live exclusive `&mut [u8]`.
    let ret = unsafe {
        raw_syscall(
            NUM_ARCHIVE_READ,
            [volume, u64::from(region), offset, ptr, buf.len() as u64, 0],
        )
    };
    count_result(ret, buf.len()).map_err(Errno::from_syscall)
}

/// Write `buf` at `offset` of work file `region` of the archive attachment
/// this driver serves, extending it as needed (`SyscallNumber::ARCHIVE_WRITE`).
///
/// # Errors
///
/// As [`archive_read`], and [`Errno::ReadOnly`] once the volume takes no
/// writes.
pub fn archive_write(volume: u64, region: u8, offset: u64, buf: &[u8]) -> Result<(), Errno> {
    let ptr = buf.as_ptr() as usize as u64;
    // SAFETY: as `volume_write`: the kernel validates the `(ptr, len)` pair
    // before reading it, and `buf` is a live shared `&[u8]`.
    let ret = unsafe {
        raw_syscall(
            NUM_ARCHIVE_WRITE,
            [volume, u64::from(region), offset, ptr, buf.len() as u64, 0],
        )
    };
    #[allow(clippy::cast_possible_wrap)] // The kernel's errno-result encoding.
    status(ret as i64)
}

/// Describe, flush or discard the volume this filesystem driver serves, as
/// `ctl` asks, answering into `reply` (`SyscallNumber::VOLUME_CTL`).
/// Returns the reply's length.
///
/// # Errors
///
/// As [`volume_read`].
pub fn volume_ctl(
    volume: u64,
    ctl: &tairix_abi::volume::VolumeCtl,
    reply: &mut [u8],
) -> Result<usize, Errno> {
    let request = ctl.encode();
    let request_ptr = request.as_ptr() as usize as u64;
    let reply_ptr = reply.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space. `request`
    // is a live local array and `reply` a live exclusive `&mut [u8]` for the
    // duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_VOLUME_CTL,
            [
                volume,
                request_ptr,
                request.len() as u64,
                reply_ptr,
                reply.len() as u64,
                0,
            ],
        )
    };
    count_result(ret, reply.len()).map_err(Errno::from_syscall)
}

/// Serve the filesystem on the volume this driver was given, or refuse it, as
/// `frame` says (`SyscallNumber::VOLUME_SERVE`, `plans/FSSERVE.md` §5).
///
/// A serve answers the call endpoint the kernel created for the driver and
/// the data window it mapped; a refusal answers `None`.
///
/// # Errors
///
/// The kernel's refusal: no grant covering `volume`, a volume already served,
/// or a frame it refuses; [`Errno::OutOfRange`] for a grant this target
/// cannot build a window over.
pub fn volume_serve(
    volume: u64,
    frame: &tairix_abi::fsserve::ServeFrame,
) -> Result<Option<(u64, crate::shm::ServeWindow)>, Errno> {
    let encoded = frame.encode();
    let mut grant = [0u8; tairix_abi::fsserve::SERVE_GRANT_LEN];
    let frame_ptr = encoded.as_ptr() as usize as u64;
    let grant_ptr = grant.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space. Both are
    // live local arrays for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_VOLUME_SERVE,
            [
                volume,
                frame_ptr,
                encoded.len() as u64,
                grant_ptr,
                grant.len() as u64,
                0,
            ],
        )
    };
    let answered = count_result(ret, grant.len()).map_err(Errno::from_syscall)?;
    served_grant(&grant, answered)
}

/// Offer a network volume (`SyscallNumber::FSSERVE_OFFER`,
/// `plans/FSSERVE.md` §6), answering the offer, the endpoint the volume's
/// calls arrive on, and the window its lanes divide.
///
/// # Errors
///
/// `offer`'s refusal to encode, the kernel's refusal, or
/// [`Errno::OutOfRange`] for a grant this target cannot build a window over.
pub fn fsserve_offer(
    offer: &tairix_abi::netattach::NetworkOffer<'_>,
) -> Result<(tairix_abi::netattach::OfferId, u64, crate::shm::ServeWindow), Errno> {
    use tairix_abi::netattach::{OfferGrant, NETWORK_OFFER_MAX, OFFER_GRANT_LEN};
    let mut frame = [0u8; NETWORK_OFFER_MAX];
    let len = offer.encode(&mut frame)?;
    let mut grant = [0u8; OFFER_GRANT_LEN];
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space. Both are
    // live local arrays for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FSSERVE_OFFER,
            [
                frame.as_ptr() as usize as u64,
                len as u64,
                grant.as_mut_ptr() as usize as u64,
                grant.len() as u64,
                0,
                0,
            ],
        )
    };
    let answered = count_result(ret, grant.len()).map_err(Errno::from_syscall)?;
    let answer = grant.get(..answered).ok_or(Errno::OutOfRange)?;
    let granted = OfferGrant::decode(answer, offer.lanes)?;
    let window = crate::shm::ServeWindow::mapped(granted.grant.window, granted.grant.window_len)
        .ok_or(Errno::OutOfRange)?;
    Ok((granted.offer, granted.grant.endpoint, window))
}

/// Attach the network volume `offer` names, as `attach` asks
/// (`SyscallNumber::FSSERVE_ATTACH`). A name or target that will not take the
/// volume is answered as such
/// ([`NetworkAttachReply`](tairix_abi::netattach::NetworkAttachReply)), the
/// offer left to be attached again.
///
/// # Errors
///
/// `attach`'s refusal to encode, or the kernel's: [`Errno::NotFound`] for an
/// offer not made for the caller, [`Errno::PermissionDenied`] for a
/// presentation it may not ask for.
pub fn fsserve_attach(
    offer: tairix_abi::netattach::OfferId,
    attach: &tairix_abi::netattach::NetworkAttach<'_>,
) -> Result<tairix_abi::netattach::NetworkAttachReply, Errno> {
    use tairix_abi::netattach::{NetworkAttachReply, ATTACH_OUTCOME_LEN, NETWORK_ATTACH_MAX};
    let mut frame = [0u8; NETWORK_ATTACH_MAX];
    let len = attach.encode(&mut frame)?;
    let mut reply = [0u8; ATTACH_OUTCOME_LEN];
    // SAFETY: as `fsserve_offer`: both pairs are live local arrays the kernel
    // validates before touching.
    let ret = unsafe {
        raw_syscall(
            NUM_FSSERVE_ATTACH,
            [
                offer.get(),
                frame.as_ptr() as usize as u64,
                len as u64,
                reply.as_mut_ptr() as usize as u64,
                reply.len() as u64,
                0,
            ],
        )
    };
    let answered = count_result(ret, reply.len()).map_err(Errno::from_syscall)?;
    NetworkAttachReply::decode(reply.get(..answered).ok_or(Errno::OutOfRange)?)
}

/// Attach the volume the disk-image file open as `fd` holds, as `attach`
/// asks (`SyscallNumber::IMAGE_ATTACH`), `dir` the directory holding it in
/// which `attach` names it, if any. Waits until the volume's driver serves or
/// refuses it; a file holding nothing the kernel attaches, a target that will
/// not take the volume and a name asked that it may not take are answered as
/// such ([`ImageAttachReply`](tairix_abi::imageattach::ImageAttachReply)).
///
/// # Errors
///
/// `attach`'s refusal to encode, or the kernel's: [`Errno::PermissionDenied`]
/// for a descriptor not the caller's own and readable, or a presentation it
/// may not ask for; [`Errno::ReadOnly`] for an attach asking
/// `Writable` of a descriptor or format that will not write; [`Errno::Busy`]
/// for a file locked against it — any lock refuses a writable attach, a
/// writer's any attach — or its volume being attached or detached;
/// [`Errno::LimitExceeded`]
/// past the caller's image bound; [`Errno::TimedOut`] for a driver that never
/// answered; [`Errno::NotAttached`] for a volume detached before the attach
/// could answer; [`Errno::Stale`] for a file name `dir` no longer holds the
/// file under. A reply the kernel cannot write back attaches nothing.
pub fn image_attach(
    fd: u32,
    attach: &tairix_abi::imageattach::ImageAttach<'_>,
    dir: Option<u32>,
) -> Result<tairix_abi::imageattach::ImageAttachReply, Errno> {
    use tairix_abi::imageattach::{ImageAttachReply, IMAGE_ATTACH_MAX, IMAGE_NO_DIRECTORY};
    use tairix_abi::netattach::ATTACH_OUTCOME_LEN;
    let mut frame = [0u8; IMAGE_ATTACH_MAX];
    let len = attach.encode(&mut frame)?;
    let mut reply = [0u8; ATTACH_OUTCOME_LEN];
    // SAFETY: as `fsserve_attach`: both pairs are live local arrays the kernel
    // validates before touching.
    let ret = unsafe {
        raw_syscall(
            NUM_IMAGE_ATTACH,
            [
                u64::from(fd),
                frame.as_ptr() as usize as u64,
                len as u64,
                reply.as_mut_ptr() as usize as u64,
                reply.len() as u64,
                u64::from(dir.unwrap_or(IMAGE_NO_DIRECTORY)),
            ],
        )
    };
    let answered = count_result(ret, reply.len()).map_err(Errno::from_syscall)?;
    ImageAttachReply::decode(reply.get(..answered).ok_or(Errno::OutOfRange)?)
}

/// An image's file opened through `at` as `access` asks, read-write where
/// possible only where `may_write` says the caller may write it.
fn open_image(
    access: tairix_abi::imageattach::ImageAccess,
    at: &dyn Fn(OpenFlags) -> Result<File, Errno>,
    may_write: &dyn Fn() -> bool,
) -> Result<File, Errno> {
    use tairix_abi::imageattach::ImageAccess;
    match access {
        ImageAccess::ReadOnly => at(OpenFlags::READ),
        ImageAccess::WritableWherePossible => {
            writable_else_readable(true, may_write, at).map(|(file, _)| file)
        }
        ImageAccess::Writable => at(OpenFlags::READ.union(OpenFlags::WRITE)),
    }
}

/// Attach the volume the disk image or archive at `path` holds, as `attach`
/// asks ([`image_attach`]), the file opened as its access asks: read-only,
/// read-write where the caller may write it, or read-write. An attach that
/// may write also hands over the directory the file's canonical path ends
/// in, opened where the caller can, with the file named in it, since an
/// archive is written by replacing its file there. The descriptors close on
/// return; the kernel keeps its own holds.
///
/// # Errors
///
/// The refusal to open `path` as asked, or [`image_attach`]'s.
pub fn image_attach_path(
    path: &[u8],
    attach: &tairix_abi::imageattach::ImageAttach<'_>,
) -> Result<tairix_abi::imageattach::ImageAttachReply, Errno> {
    use tairix_abi::imageattach::{ImageAccess, ImageAttach};
    let placed = match attach.access {
        ImageAccess::ReadOnly => None,
        ImageAccess::WritableWherePossible | ImageAccess::Writable => image_directory(path),
    };
    let Some((dir, canonical)) = placed else {
        let file = open_image(
            attach.access,
            &|flags| File::open(path, flags).map_err(Errno::from_syscall),
            &|| access(path, Access::WRITE, AtFlags::empty()).is_ok(),
        )?;
        return image_attach(file.fd(), attach, None);
    };
    let leaf = tairix_path::leaf_name(&canonical);
    let file = open_image(
        attach.access,
        &|flags| {
            dir.open_file(leaf.as_bytes(), flags.union(OpenFlags::NO_FOLLOW))
                .map_err(Errno::from_syscall)
        },
        &|| {
            dir.access(leaf.as_bytes(), Access::WRITE, AtFlags::NO_FOLLOW)
                .is_ok()
        },
    )?;
    let named = ImageAttach {
        file_name: Some(leaf),
        ..*attach
    };
    image_attach(file.fd(), &named, Some(dir.fd()))
}

/// The directory `path`'s canonical spelling ends in, opened, and that
/// spelling; `None` where either is refused, which leaves an archive at
/// `path` attachable read-only.
fn image_directory(path: &[u8]) -> Option<(Dir, alloc::string::String)> {
    let path = core::str::from_utf8(path).ok()?;
    let canonical = realpath(path, tairix_abi::RealpathMode::Existing).ok()?;
    let dir = Dir::open(tairix_path::dir_name(&canonical).as_bytes()).ok()?;
    Some((dir, canonical))
}

/// Tell the kernel `op` of a network volume this server offered
/// (`SyscallNumber::FSSERVE_CTL`).
///
/// # Errors
///
/// The kernel's refusal: [`Errno::NotFound`] for an offer another server made.
pub fn fsserve_ctl(
    offer: tairix_abi::netattach::OfferId,
    op: tairix_abi::netattach::FsserveCtl,
) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the call reads no caller
    // memory.
    let ret = unsafe {
        raw_syscall(
            NUM_FSSERVE_CTL,
            [offer.get(), u64::from(op.as_u32()), 0, 0, 0, 0],
        )
    };
    status(ret.cast_signed())
}

/// Project an attached volume's subtree at a directory
/// (`SyscallNumber::VIEW_BIND`, `plans/NEW-NAMESPACE.md` NS-4a).
///
/// # Errors
///
/// `request`'s refusal to encode, or the kernel's.
pub fn view_bind(request: &tairix_abi::volume::ViewBindRequest<'_>) -> Result<(), Errno> {
    let mut frame = [0u8; tairix_abi::volume::VIEW_BIND_MAX];
    let len = request.encode(&mut frame)?;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair, a live local array, before reading it.
    let ret = unsafe {
        raw_syscall(
            NUM_VIEW_BIND,
            [frame.as_ptr() as usize as u64, len as u64, 0, 0, 0, 0],
        )
    };
    status(ret.cast_signed())
}

/// Withdraw the projection at `target` (`SyscallNumber::VIEW_UNBIND`).
///
/// # Errors
///
/// The kernel's refusal.
pub fn view_unbind(target: &str) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair, a live borrowed string, before reading it.
    let ret = unsafe {
        raw_syscall(
            NUM_VIEW_UNBIND,
            [
                target.as_ptr() as usize as u64,
                target.len() as u64,
                0,
                0,
                0,
                0,
            ],
        )
    };
    status(ret.cast_signed())
}

/// What a `volume_serve` answer of `answered` bytes of `grant` grants, read
/// only as far as the kernel wrote it: nothing for a refusal's empty answer,
/// else the endpoint and window.
fn served_grant(
    grant: &[u8; tairix_abi::fsserve::SERVE_GRANT_LEN],
    answered: usize,
) -> Result<Option<(u64, crate::shm::ServeWindow)>, Errno> {
    let answer = grant.get(..answered).ok_or(Errno::OutOfRange)?;
    if answer.is_empty() {
        return Ok(None);
    }
    let grant = tairix_abi::fsserve::ServeGrant::decode(answer, tairix_abi::fsserve::Lanes::ONE)?;
    let window =
        crate::shm::ServeWindow::mapped(grant.window, grant.window_len).ok_or(Errno::OutOfRange)?;
    Ok(Some((grant.endpoint, window)))
}

/// Map the `[offset, offset + len)` sub-region of a **granted** device MMIO
/// window into the calling driver's own address space
/// (`SyscallNumber::MMIO_MAP`, `plans/PI.md` P10 chunk 5d-0).
///
/// `handle` is an unforgeable, kernel-issued device-resource grant handle —
/// never a raw physical address: the kernel resolves it
/// **owner-checked against the calling task**, confirms it names a memory
/// window, confirms `[offset, offset + len)` lies wholly inside that window,
/// and maps only that sub-region, never executable — with the caching the
/// grant names, or for a memory region the `caching` its device states,
/// which every other grant leaves `None`. A forged or another driver's handle
/// resolves to nothing and is refused, as is a sub-region escaping the grant.
/// Mapping a bounded sub-region (not the whole grant) is what lets a driver
/// granted a large outbound bus aperture map just the single BAR it
/// enumerated rather than the entire window. The call
/// carries `CAP_MMIO_MAP` (enforced by the kernel before any state is
/// touched).
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the base virtual address of
/// the newly mapped sub-region, and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`). The wrapper surfaces that
/// raw signed value so the caller decides how to react; it adds no authority
/// and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 mmio_map-result encoding (base ≥ 0, else -errno).
pub fn mmio_map(handle: u64, offset: u64, len: usize, caching: Option<RegionCaching>) -> i64 {
    let caching = RegionCaching::arg(caching);
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `mmio_map`
    // dereferences no user pointer; it resolves the grant handle and maps the
    // requested sub-region into the caller's own space, returning its base.
    let ret = unsafe { raw_syscall(NUM_MMIO_MAP, [handle, offset, len as u64, caching, 0, 0]) };
    ret as i64
}

/// Unmap the window [`mmio_map`] mapped at `base` in the calling driver
/// (`SyscallNumber::MMIO_UNMAP`), so a region larger than the driver's
/// device window is used a part at a time.
///
/// Returns `0`, or `-errno`: `NotFound` for a `base` that is not where a
/// live window of the caller begins, which unmaps nothing.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // `0` or `-errno`, which fits an i64.
pub fn mmio_unmap(base: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `base` is a lookup key in the
    // caller's own window, never dereferenced.
    let ret = unsafe { raw_syscall(NUM_MMIO_UNMAP, [base, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Read one value from a granted legacy I/O port
/// (`SyscallNumber::PORT_READ`, `plans/TIMESYNC.md` TS-3).
///
/// `handle` is an unforgeable, kernel-issued device-resource grant handle —
/// never a bare port number's licence: the kernel resolves it owner-checked
/// against the calling task, confirms it names a port range, and confirms
/// the whole `port .. port + width` transfer lies inside it before issuing
/// anything. A driver therefore addresses exactly the range its matched node
/// requested; unbounded port I/O would reach the interrupt controller, the
/// DMA controller, and the reset line.
///
/// The result follows the standard `abi-v1` signed-register convention: a
/// non-negative value is the value read, zero-extended, and a negative value
/// is `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 result encoding (value ≥ 0, else -errno).
pub fn port_read(handle: u64, port: u16, width: PortWidth) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `port_read` dereferences no user
    // pointer; it resolves the grant handle and issues one bounded transfer.
    let ret = unsafe {
        raw_syscall(
            NUM_PORT_READ,
            [handle, u64::from(port), width.bytes(), 0, 0, 0],
        )
    };
    ret as i64
}

/// Write one value to a granted legacy I/O port
/// (`SyscallNumber::PORT_WRITE`).
///
/// Gated exactly as [`port_read`]; only the width's own bits of `value`
/// reach the bus. Returns `0` on success or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 result encoding (0, else -errno).
pub fn port_write(handle: u64, port: u16, width: PortWidth, value: u32) -> i64 {
    // SAFETY: as `port_read` — no user pointer crosses the trap.
    let ret = unsafe {
        raw_syscall(
            NUM_PORT_WRITE,
            [
                handle,
                u64::from(port),
                width.bytes(),
                u64::from(value),
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Allocate a coherent DMA buffer for the calling driver, bounded by a
/// granted device DMA constraint (`SyscallNumber::DMA_ALLOC`, `plans/PI.md`
/// P10 chunk 5d-0).
///
/// `handle` is an unforgeable, kernel-issued device-resource grant handle —
/// never a raw physical address: the kernel resolves it
/// **owner-checked against the calling task**, confirms it names a DMA
/// constraint, carves a zeroed, coherent buffer of `len` bytes the device
/// reaches at contiguous addresses within the grant's addressing limit and the
/// `reach` address bits the device drives (`64` for all of them), maps it
/// `RW`, non-executable,
/// guard-bracketed into the caller's own address space, writes the buffer's
/// **device-visible** base address to `device_out`, and returns the base
/// **user virtual address** the driver's CPU accesses go through. The call
/// carries `CAP_MEM_DMA` (enforced by the kernel before any state is
/// touched).
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the buffer's base virtual
/// address, and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`) — `device_out` is left
/// untouched on a negative result. The wrapper surfaces that raw signed
/// value so the caller decides how to react; it adds no authority and hides
/// no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 dma_alloc-result encoding (base ≥ 0, else -errno).
pub fn dma_alloc(handle: u64, len: usize, reach: DmaReach, device_out: &mut u64) -> i64 {
    let ptr = core::ptr::from_mut::<u64>(device_out) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `device_out`
    // is a live exclusive `&mut u64` for the duration of the call, so the
    // pointer denotes writable memory the kernel may fill with the
    // device-visible base; the kernel validates it against the caller's own
    // address space before writing.
    let ret = unsafe {
        raw_syscall(
            NUM_DMA_ALLOC,
            [handle, len as u64, u64::from(reach.bits()), ptr, 0, 0],
        )
    };
    ret as i64
}

/// Release a coherent DMA buffer previously carved by [`dma_alloc`]
/// (`SyscallNumber::DMA_FREE`) — the symmetric free a long-running driver
/// calls so each transfer's bounce buffers are reclaimed rather than leaked
/// until the process exits.
///
/// `handle` is the same unforgeable, kernel-issued DMA-constraint grant
/// handle the matching [`dma_alloc`] was called with, and `cpu_va` is the
/// base **user virtual address** that `dma_alloc` returned. The kernel
/// resolves the handle **owner-checked against the calling task**, confirms
/// it names a DMA constraint, and releases the buffer based at `cpu_va` from
/// the caller's own address space, zeroing every backing byte (zero-on-free)
/// before the frames return to the allocator. A forged or foreign handle, or
/// a `cpu_va` that is not the base of a live carve, fails closed without
/// releasing anything. The call carries `CAP_MEM_DMA` (enforced by the kernel
/// before any state is touched).
///
/// Returns `0` on success, or `-errno` (recover the [`tairix_abi::Errno`]
/// discriminant as `-ret`). The wrapper surfaces the raw signed value and
/// hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 dma_free-result encoding (0, else -errno).
pub fn dma_free(handle: u64, cpu_va: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `dma_free` dereferences no user
    // pointer; it resolves the grant handle and releases the carve named by
    // `cpu_va` from the caller's own address space.
    let ret = unsafe { raw_syscall(NUM_DMA_FREE, [handle, cpu_va, 0, 0, 0, 0]) };
    ret as i64
}

/// Watch the exit of the process instance `peer` on the calling thread's
/// behalf (`SyscallNumber::PEER_WATCH`). Idempotent.
///
/// The thread then parks on a wait-set member of kind
/// [`tairix_abi::WaitSourceKind::PeerExit`] (id `0`) for every watch it holds
/// and takes each exit with [`peer_exit_take`].
///
/// # Errors
///
/// [`Errno::NotFound`] when no live process is that instance — the caller
/// treats the peer as already gone — and [`Errno::OutOfMemory`] when the
/// kernel cannot record the watch.
pub fn peer_watch(peer: ProcId) -> Result<(), Errno> {
    peer_watch_call(PeerWatchOp::Watch, &mut peer.to_le_bytes())
}

/// Stop watching `peer`.
///
/// # Errors
///
/// [`Errno::NotFound`] when it was not watched, including a watch that has
/// already fired.
pub fn peer_unwatch(peer: ProcId) -> Result<(), Errno> {
    peer_watch_call(PeerWatchOp::Unwatch, &mut peer.to_le_bytes())
}

/// Take the oldest exit of a process the calling thread watched.
///
/// # Errors
///
/// [`Errno::WouldBlock`] when none is waiting.
pub fn peer_exit_take() -> Result<ProcId, Errno> {
    let mut instance = [0u8; tairix_abi::PROC_ID_LEN];
    peer_watch_call(PeerWatchOp::Take, &mut instance)?;
    Ok(ProcId::from_raw(instance))
}

fn peer_watch_call(
    op: PeerWatchOp,
    instance: &mut [u8; tairix_abi::PROC_ID_LEN],
) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // the caller's `instance` array, live across the call, exactly the length
    // passed, and mutable because a take writes into it; the kernel acts only
    // on the calling thread's own watches.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_PEER_WATCH,
            [
                u64::from(op.as_u32()),
                instance.as_mut_ptr() as u64,
                instance.len() as u64,
                0,
                0,
                0,
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Declare the calling driver's device quiesced, releasing the DMA memory
/// earlier drivers of its hardware-tree node left in quarantine
/// (`SyscallNumber::DMA_QUIESCED`).
///
/// Called once the device has been reset and can no longer reach memory an
/// earlier instance handed it. The kernel resolves the caller's node and
/// admission generation itself and frees only what an earlier instance
/// carved. The call carries `CAP_MEM_DMA`.
///
/// Returns the bytes freed, or `-errno` (recover the [`tairix_abi::Errno`]
/// discriminant as `-ret`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 encoding (bytes, else -errno).
pub fn dma_quiesced() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap, and this one takes no argument.
    let ret = unsafe { raw_syscall(NUM_DMA_QUIESCED, [0; 6]) };
    ret as i64
}

/// Make a context of the calling driver's device's DMA from its `Dma` grant
/// `dma`: a domain the driver makes current in turn, of device addresses
/// reaching at least `reach` bytes where the unit reaches that far
/// (`SyscallNumber::DMA_CONTEXT_CREATE`). The bytes its domain holds, which
/// the driver is charged until it ends, are written to `charged`.
///
/// Returns the context's handle, which [`dma_alloc`] takes in the grant's
/// place to carve into it, or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // A handle or -errno, which fits an i64.
pub fn dma_context_create(dma: u64, reach: u64, charged: &mut u64) -> i64 {
    let out = core::ptr::from_mut::<u64>(charged) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `charged` is a live exclusive
    // `&mut u64` for the duration of the call, which the kernel validates
    // against the caller's address space before writing it.
    let ret = unsafe { raw_syscall(NUM_DMA_CONTEXT_CREATE, [dma, reach, out, 0, 0, 0]) };
    ret as i64
}

/// Make the context `context` names the one the calling driver's device
/// reaches memory through (`SyscallNumber::DMA_CONTEXT_SELECT`).
///
/// Returns `0`, or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // `0` or `-errno`, which fits an i64.
pub fn dma_context_select(context: u64) -> i64 {
    // SAFETY: as `dma_context_create`; the argument is a handle the kernel
    // resolves.
    let ret = unsafe { raw_syscall(NUM_DMA_CONTEXT_SELECT, [context, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// End the context `context` names (`SyscallNumber::DMA_CONTEXT_END`).
///
/// Returns `0`, or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // `0` or `-errno`, which fits an i64.
pub fn dma_context_end(context: u64) -> i64 {
    // SAFETY: as `dma_context_select`.
    let ret = unsafe { raw_syscall(NUM_DMA_CONTEXT_END, [context, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Cycle the reset the kernel holds for the calling driver's device, which
/// comes back with no context current (`SyscallNumber::DEVICE_RESET`).
///
/// Returns `0`, or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // `0` or `-errno`, which fits an i64.
pub fn device_reset() -> i64 {
    // SAFETY: as `dma_context_create`; the call takes no argument.
    let ret = unsafe { raw_syscall(NUM_DEVICE_RESET, [0; 6]) };
    ret as i64
}

/// Bind interrupt `line` to the calling task, minting an unforgeable
/// [`tairix_abi::IrqHandle`] (`SyscallNumber::IRQ_BIND`).
///
/// `line` is the architecture interrupt-line identifier the driver received
/// as an [`HwResourceKind::Irq`](tairix_abi::hwtree::HwResourceKind) grant on
/// its matched node — a discovered value, never a board
/// constant. The call carries `CAP_IRQ_BIND` (enforced by the kernel before
/// any state is touched); the minted handle is re-keyed to the calling task,
/// so only this task can `irq_wait` on it.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the raw `IrqHandle`, and a
/// negative value is `-errno` (recover the [`tairix_abi::Errno`] discriminant
/// as `-ret`). The wrapper surfaces that raw signed value; it adds no
/// authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 irq_bind-result encoding (handle ≥ 0, else -errno).
pub fn irq_bind(line: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `irq_bind`
    // dereferences no user pointer; it records the binding and returns a
    // handle.
    let ret = unsafe { raw_syscall(NUM_IRQ_BIND, [u64::from(line), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Park the calling task until the interrupt bound to `handle` fires, the
/// `timeout_ns` deadline elapses, or the binding disappears
/// (`SyscallNumber::IRQ_WAIT`).
///
/// `handle` is the [`tairix_abi::IrqHandle`] a prior [`irq_bind`] minted for
/// this task; the kernel re-checks the binding owner-side on every call and
/// parks the task off the run queue between polls (no busy-wait). Pass
/// [`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS) to wait unbounded. The kernel
/// re-arms the bound line on the driver's behalf across the park (the driver
/// holds no controller access), so an interrupt-driven driver loops
/// `irq_wait` → drain → `irq_wait` without touching hardware
/// interrupt-controller state.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: `0` on a fire, and a negative value is `-errno`
/// (`Errno::TimedOut` on the deadline, `Errno::NotFound` for a forged or
/// released handle, `Errno::DeviceFault` for a quarantined line, and
/// `Errno::Silenced`, once, when the kernel silenced the device — recover the
/// discriminant as `-ret`). The wrapper surfaces that raw signed value and
/// hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 irq_wait-result encoding (0, else -errno).
pub fn irq_wait(handle: u64, timeout_ns: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the handle owner-side on the far side of the trap.
    // `irq_wait` dereferences no user pointer.
    let ret = unsafe { raw_syscall(NUM_IRQ_WAIT, [handle, timeout_ns, 0, 0, 0, 0]) };
    ret as i64
}

/// Let the line of the IRQ binding `handle` go without waiting
/// (`SyscallNumber::IRQ_REARM`): a driver that has serviced its device says so,
/// so a line it shares delivers another device's interrupt meanwhile. On a
/// line signalling by level that answers every fire so far, taken by an
/// [`irq_wait`] or not; an edge or a message not yet taken stays for the next.
/// Returns `0`, or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 result encoding (0, else -errno).
pub fn irq_rearm(handle: u64) -> i64 {
    // SAFETY: as `irq_wait`: the kernel validates the handle owner-side, and
    // no user pointer is dereferenced.
    let ret = unsafe { raw_syscall(NUM_IRQ_REARM, [handle, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Take the machine's CPU frequency mechanism role, declaring the operating
/// range this driver can deliver (`SyscallNumber::CPUFREQ_BIND`).
///
/// The kernel's governor then publishes a target rate for this driver to
/// apply; it re-validates `limits` on the far side of the trap and refuses a
/// range no governor could pick from. Needs `CAP_CPUFREQ`, which is held by
/// the autoloaded frequency driver alone.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the binding handle, and a
/// negative value is `-errno` (`Errno::AlreadyExists` when a mechanism is
/// already bound, `Errno::OutOfRange` for an unusable range — recover the
/// discriminant as `-ret`). The wrapper surfaces that raw signed value and
/// hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 handle-or-`-errno` encoding.
pub fn cpufreq_bind(limits: &CpuFreqLimits) -> i64 {
    let bytes = limits.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. The pointer argument names
    // `CpuFreqLimits::WIRE_LEN` bytes of this frame's own array, which
    // outlives the call, and the kernel copies it in through its checked
    // `copy_from_user` boundary.
    let ret = unsafe { raw_syscall(NUM_CPUFREQ_BIND, [bytes.as_ptr() as u64, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Park the calling task until the governor's target differs from `last_seq`,
/// then read it back (`SyscallNumber::CPUFREQ_WAIT`).
///
/// `handle` is the binding a prior [`cpufreq_bind`] issued; the kernel
/// re-checks it against the holding process on every call and parks the task
/// off the run queue until the target moves (no busy-wait, and no timeout to
/// pass — the kernel wakes the waiter both on a demand change and at the
/// point its own decay would next move the rate). Pass `0` on the first call
/// to be answered immediately with the current target.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: `0` with `target` written, and a negative value is
/// `-errno` (`Errno::NotFound` for a forged or released handle,
/// `Errno::Interrupted` when a signal unwound the wait — recover the
/// discriminant as `-ret`). `target` is left untouched on a negative result.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 `0`-or-`-errno` encoding.
pub fn cpufreq_wait(handle: i64, last_seq: u64, target: &mut CpuFreqTarget) -> i64 {
    let mut bytes = [0u8; CpuFreqTarget::WIRE_LEN];
    // SAFETY: as `cpufreq_bind` — the pointer names this frame's own array
    // and the kernel writes it through its checked `copy_to_user` boundary.
    let ret = unsafe {
        raw_syscall(
            NUM_CPUFREQ_WAIT,
            [
                handle.cast_unsigned(),
                last_seq,
                bytes.as_mut_ptr() as u64,
                0,
                0,
                0,
            ],
        )
    } as i64;
    if ret == 0 {
        // A decode failure would mean the kernel wrote a record this build
        // cannot read, so the target is left as the caller had it rather than
        // guessed at (fail closed).
        match CpuFreqTarget::from_bytes(&bytes) {
            Ok(decoded) => *target = decoded,
            Err(err) => return -(err as i64),
        }
    }
    ret
}

/// A system notice topic's current payload, decoded.
///
/// # Errors
///
/// The kernel's refusal — [`Errno::NotFound`] for a topic nothing has
/// published yet — or the payload's own refusal of what it read.
pub fn notice(topic: NoticeTopic) -> Result<Notice, Errno> {
    let mut buf = [0u8; NOTICE_PAYLOAD_MAX];
    let read = notice_read(topic, &mut buf);
    if read < 0 {
        return Err(Errno::from_syscall(read));
    }
    // Narrowed rather than cast: `usize` is 32 bits on a wasm32 build.
    let read = usize::try_from(read).map_err(|_| Errno::OutOfRange)?;
    Notice::decode(topic, buf.get(..read).ok_or(Errno::OutOfRange)?)
}

/// Read a system notice topic's current payload
/// (`SyscallNumber::NOTICE_READ`, `plans/NOTICE.md`).
///
/// `buf` receives exactly the topic's own payload length; a buffer shorter
/// than that is refused rather than answered with a truncated value, so a
/// caller sizing to [`tairix_abi::NOTICE_PAYLOAD_MAX`] is always big enough.
/// Unprivileged and non-blocking: a subscriber woken by the topic's edge
/// converges without an IPC round trip on the loop that owes the user a
/// frame.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the byte count written, and a
/// negative value is `-errno` (`Errno::NotFound` for a topic nothing has
/// published yet, `Errno::OutOfRange` for an unknown topic — recover the
/// discriminant as `-ret`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-`-errno` encoding.
pub fn notice_read(topic: NoticeTopic, buf: &mut [u8]) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. The pointer names `buf.len()`
    // bytes the caller owns for the duration of the call, and the kernel
    // writes them through its checked `copy_to_user` boundary.
    let ret = unsafe {
        raw_syscall(
            NUM_NOTICE_READ,
            [
                u64::from(topic.as_u32()),
                buf.as_mut_ptr() as u64,
                buf.len() as u64,
                0,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Publish a system notice topic's current value
/// (`SyscallNumber::NOTICE_PUBLISH`, `plans/NOTICE.md`).
///
/// Authority is the topic's own and needs no capability: the desktop topic
/// admits only the holder of a seat's live display lease, the audio topics
/// only the process bound to the audio service's endpoint, the network topic
/// only the one bound to the network stack's, and a kernel-owned topic
/// admits nobody. Publishing the value already in force moves no
/// generation and wakes no subscriber, so a publisher may re-state the
/// current value freely.
///
/// Returns `0` on success, or `-errno` (`Errno::PermissionDenied` without the
/// topic's authority, `Errno::OutOfRange` for an unknown topic — recover the
/// discriminant as `-ret`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 `0`-or-`-errno` encoding.
pub fn notice_publish(notice: &Notice) -> i64 {
    let mut bytes = [0u8; NOTICE_PAYLOAD_MAX];
    let len = match notice.encode(&mut bytes) {
        Ok(len) => len,
        // Unreachable for a well-formed notice (the buffer is the ceiling
        // every payload fits), and reported rather than published blank.
        Err(err) => return err.to_syscall(),
    };
    // SAFETY: as `notice_read` — the pointer names this frame's own array,
    // which outlives the call, and the kernel copies it in through its
    // checked `copy_from_user` boundary.
    let ret = unsafe {
        raw_syscall(
            NUM_NOTICE_PUBLISH,
            [
                u64::from(notice.topic().as_u32()),
                bytes.as_ptr() as u64,
                len as u64,
                0,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Wait for a child-process event, reading back the typed status record
/// (`SyscallNumber::WAIT`, `plans/SPAWN.md` SP6/SP9).
///
/// `pid` is either a specific child's PID or [`tairix_abi::WAIT_PID_ANY`] to
/// wait for whichever of the caller's children reports next. On success the
/// kernel writes a [`tairix_abi::WaitStatusRecord`] — decoded here into the
/// typed [`WaitStatus`] (`Exited` for a reaped child, `Stopped` for a child
/// halted by [`Signal::Stop`] when `flags` carries
/// [`WaitFlags::STOPPED`]) — and returns the reported child's PID. A
/// process may only wait on its **own** children; the kernel validates the
/// parent/child relationship and fails closed.
///
/// The kernel encodes the result as a signed register following the
/// standard `abi-v1` convention: a non-negative value is the reported
/// child's PID, and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`) — `status` is left
/// untouched on a negative result. A record the kernel wrote but this
/// wrapper cannot decode is refused as `-OutOfRange` rather than guessed
/// at (fail closed). The wrapper surfaces the raw signed value so the
/// caller decides how to react; it adds no authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 wait-result encoding (PID ≥ 0, else -errno).
pub fn wait(pid: i64, status: &mut WaitStatus, flags: WaitFlags) -> i64 {
    let mut record = tairix_abi::WaitStatusRecord::default();
    let ptr = core::ptr::addr_of_mut!(record) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `status` pointer against the caller's address space before
    // writing the record to it. `record` is a live exclusive local for the
    // duration of the call, so the pointer denotes writable memory the
    // kernel may fill.
    let ret = unsafe {
        raw_syscall(
            NUM_WAIT,
            [i64_arg(pid), ptr, u64::from(flags.bits()), 0, 0, 0],
        )
    };
    let ret = ret as i64;
    if ret >= 0 {
        match record.decode() {
            Ok(decoded) => *status = decoded,
            Err(err) => return err.to_syscall(),
        }
    }
    ret
}

/// Poll for a child process without blocking (`SyscallNumber::WAIT` with
/// [`WaitFlags::NONBLOCK`]) — the non-blocking companion to [`wait`].
///
/// This is the reap a shell's job control performs to report finished
/// background jobs before the next prompt, and PID 1 `init` uses to reap the
/// session without parking. `pid` is a specific child's PID or
/// [`tairix_abi::WAIT_PID_ANY`]. If a matching child has already exited it is
/// reaped: its exit code is written into `status` and its PID returned. If a
/// matching child is still running the kernel does **not** block; it returns
/// the raw negative encoding of [`tairix_abi::Errno::WouldBlock`] and leaves
/// `status` untouched.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the reaped child's PID, and a
/// negative value is `-errno` (recover the [`tairix_abi::Errno`] discriminant
/// as `-ret`) — `Errno::WouldBlock` means "no child ready yet", any other
/// negative value is a genuine failure (e.g. `NotFound`, no such child). The
/// wrapper surfaces that raw signed value so the caller decides how to react;
/// it adds no authority and hides no error.
#[must_use]
pub fn try_wait(pid: i64, status: &mut WaitStatus) -> i64 {
    wait(pid, status, WaitFlags::NONBLOCK)
}

/// Block until the child selected by `pid` **terminates**, reap it, and
/// report its exit code — the simple form of [`wait`] for a parent with no
/// job control (PID 1 reaping a session, login reaping a shell).
///
/// Never reports a stopped child (it passes no [`WaitFlags::STOPPED`]), so
/// `code` is always an exit code. Returns the reaped child's PID, or the
/// `-errno` encoding exactly as [`wait`] does; `code` is untouched on a
/// negative result.
#[must_use]
pub fn wait_exit(pid: i64, code: &mut i32) -> i64 {
    wait_exit_with(pid, code, WaitFlags::empty())
}

/// Reap the child `pid` without blocking and say what became of it
/// ([`tairix_abi::Reap::of_wait`]): the one reading of a non-blocking `wait`
/// every reactor that watches its own children shares.
#[must_use]
pub fn try_reap(pid: i64) -> tairix_abi::Reap {
    let mut status = WaitStatus::Exited(0);
    tairix_abi::Reap::of_wait(try_wait(pid, &mut status), status)
}

/// Reap the child selected by `pid` **if one has already terminated**, without
/// blocking — the non-blocking sibling of [`wait_exit`].
///
/// The reap a reactor performs after a wait-set reported a
/// [`WaitSourceKind::Child`] member ready:
/// that readiness is a peek, so the reap must not park the loop that also owes
/// other members an answer. Returns the reaped child's PID, or the `-errno`
/// encoding exactly as [`wait`] does — `Errno::WouldBlock` when no child has
/// terminated yet; `code` is untouched on a negative result.
#[must_use]
pub fn try_wait_exit(pid: i64, code: &mut i32) -> i64 {
    wait_exit_with(pid, code, WaitFlags::NONBLOCK)
}

/// The one status-to-exit-code path [`wait_exit`] and [`try_wait_exit`] share,
/// so the blocking and non-blocking forms cannot disagree on how a stop report
/// is refused.
fn wait_exit_with(pid: i64, code: &mut i32, flags: WaitFlags) -> i64 {
    let mut status = WaitStatus::Exited(0);
    let ret = wait(pid, &mut status, flags);
    if ret >= 0 {
        match status {
            WaitStatus::Exited(exit_code) => *code = exit_code,
            // Unreachable without the STOPPED flag; refuse rather than
            // fabricate an exit code from a stop report.
            WaitStatus::Stopped(_) => return tairix_abi::Errno::OutOfRange.to_syscall(),
        }
    }
    ret
}

/// Deliver control signal `signal` to process `pid`
/// (`SyscallNumber::SIGNAL`, `plans/SPAWN.md` SP7, `plans/NEW-TASKBAR.md`
/// T11).
///
/// The kernel identifies the sender from its own current-task slot (never a
/// caller-supplied identity) and settles the target in precedence order: a
/// live **child** of the caller needs no capability, a target owned by the
/// caller's **own principal** needs none either, and only a caller holding
/// `CAP_PROC_CONTROL` may signal a process belonging to a *different*
/// principal. Everything else fails closed, and the cross-principal decision
/// is audited whichever way it goes.
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: `0` on success, and a negative value is `-errno`
/// (recover the [`tairix_abi::Errno`] discriminant as `-ret`) —
/// `Errno::NotFound` when `pid` names no live task, `Errno::PermissionDenied`
/// when the caller holds no authority over another principal's process, and
/// `Errno::NotImplemented` until the kernel's signal producer is installed.
/// The wrapper surfaces that raw signed value; it adds no authority and hides
/// no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn signal(pid: i64, signal: Signal) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel authorises
    // the target and validates the signal value on the far side of the trap.
    // `signal` dereferences no user pointer.
    let ret = unsafe {
        raw_syscall(
            NUM_SIGNAL,
            [i64_arg(pid), u64::from(signal.as_u32()), 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Stop this process, as a terminal's suspend key would; the call returns once
/// something continues it.
///
/// What a full-screen program does on its own suspend key once it has given
/// its terminal back, since that key reaches it as a byte rather than a
/// signal while its input is raw.
///
/// # Errors
///
/// The kernel's refusal of this process's own origin, or of the signal.
pub fn stop_self() -> Result<(), Errno> {
    let origin = self_origin().map_err(Errno::from_syscall)?;
    let pid = i64::try_from(origin.pid()).map_err(|_| Errno::OutOfRange)?;
    let ret = signal(pid, Signal::Stop);
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Move process `pid` to the time-shared scheduling service level
/// `priority` (`SyscallNumber::SCHED_SET_PRIORITY`, `plans/NEW-TASKBAR.md`
/// T12).
///
/// The kernel identifies the caller from its own current-task slot (never a
/// caller-supplied identity) and settles the target exactly as [`signal`]
/// does: a live **child** of the caller needs no capability, a target owned
/// by the caller's **own principal** needs none either, and only a caller
/// holding `CAP_PROC_CONTROL` may act on a process belonging to a
/// *different* principal. **Raising** the level (toward
/// [`SchedPriority::High`]) additionally requires `CAP_PROC_CONTROL`
/// whatever the target rule, so no user can weight their own work above
/// other principals' fair share; lowering and re-stating the current level
/// follow the plain target rule. Cross-principal outcomes and every raise
/// attempt are audited.
///
/// The kernel encodes the result as a signed register following the
/// standard `abi-v1` convention: `0` on success, and a negative value is
/// `-errno` (recover the [`tairix_abi::Errno`] discriminant as `-ret`) —
/// `Errno::NotFound` when `pid` names no live task,
/// `Errno::PermissionDenied` when the caller holds no authority over the
/// target or the raise, and `Errno::NotImplemented` until the kernel's
/// scheduler control is installed. The wrapper surfaces that raw signed
/// value; it adds no authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn sched_set_priority(pid: i64, priority: SchedPriority) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel authorises
    // the target and validates the level value on the far side of the trap.
    // `sched_set_priority` dereferences no user pointer.
    let ret = unsafe {
        raw_syscall(
            NUM_SCHED_SET_PRIORITY,
            [i64_arg(pid), u64::from(priority.as_u32()), 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Power the machine off or restart it
/// (`SyscallNumber::SYSTEM_POWER`, `plans/NEW-TASKBAR.md` T13).
///
/// The kernel identifies the caller from its own current-task slot (never a
/// caller-supplied identity) and admits the transition only to a holder of
/// `CAP_SYSTEM_POWER` — stopping the machine ends every other principal's
/// session, so it is an administrator's authority. It then flushes every
/// mounted volume before asking the platform to stop: a volume that will
/// not flush aborts the transition and the machine keeps running, rather
/// than losing writes that never reached stable media.
///
/// **This call returns only when the transition was refused.** A transition
/// the platform performs never comes back, so there is no success value to
/// report. The kernel encodes a refusal as a signed register following the
/// standard `abi-v1` convention: a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`) —
/// `Errno::PermissionDenied` when the caller does not hold the capability,
/// the flush's own error when a volume could not be flushed, and
/// `Errno::NotSupported` on a port with no power-off or reset primitive.
/// The wrapper surfaces that raw signed value; it adds no authority and
/// hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn system_power(action: PowerAction) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel checks the
    // caller's capability and decodes the action on the far side of the
    // trap. `system_power` dereferences no user pointer.
    let ret = unsafe {
        raw_syscall(
            NUM_SYSTEM_POWER,
            [u64::from(action.as_u32()), 0, 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Grant (or release) the console's controlling (foreground) ownership —
/// the exclusive drain right on its input queue and the target the
/// cooked-mode line discipline delivers `^C`/`^Z` to
/// (`SyscallNumber::CONSOLE_FOREGROUND`, `plans/SPAWN.md` SP9,
/// `plans/DISPLAY.md` D5 — the `tcsetpgrp` analogue).
///
/// `fd` is a readable inherited standard-stream descriptor naming the
/// console (the shell passes [`tairix_abi::STDIN`]); `pid` is a live child
/// of the caller to make the owner, the caller's own pid to hold the
/// terminal itself, or `0` to release. While an owner is recorded, only it
/// may `stream_read` or `stream_input_mode` that console — every other task
/// sees `Errno::NotForeground`, a parked reader included. The kernel
/// authorises the child through the same parent/child bookkeeping
/// `wait`/`signal` use, owner/granter-checks the transition itself (a
/// bystander can neither take nor clear the ownership), and fails closed
/// on everything else.
///
/// The kernel encodes the result as a signed register following the
/// standard `abi-v1` convention: `0` on success, and a negative value is
/// `-errno`. The wrapper surfaces that raw signed value; it adds no
/// authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn console_foreground(fd: u32, pid: i64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel resolves
    // `fd` against the caller's own descriptor table and authorises `pid`
    // on the far side of the trap. `console_foreground` dereferences no
    // user pointer.
    let ret = unsafe {
        raw_syscall(
            NUM_CONSOLE_FOREGROUND,
            [u64::from(fd), i64_arg(pid), 0, 0, 0, 0],
        )
    };
    ret as i64
}

/// Whether the caller holds the controlling (foreground) ownership of the
/// terminal `fd` names (`SyscallNumber::FOREGROUND_HELD`, the `tcgetpgrp`
/// question asked of oneself).
///
/// A program that draws on its terminal only while it is in the foreground
/// asks this once and then watches a `WaitSourceKind::Foreground` member on
/// the same descriptor for every change of hands.
///
/// # Errors
///
/// `Errno::NotFound` for a descriptor naming no terminal of the caller's,
/// `Errno::NotImplemented` for a console that is not installed, and
/// `Errno::PermissionDenied` without `CAP_CONSOLE_READ`.
pub fn foreground_held(fd: u32) -> Result<bool, Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel resolves
    // `fd` against the caller's own descriptor table on the far side of the
    // trap. `foreground_held` dereferences no user pointer.
    let ret = unsafe { raw_syscall(NUM_FOREGROUND_HELD, [u64::from(fd), 0, 0, 0, 0, 0]) };
    #[allow(
        clippy::cast_possible_wrap,
        reason = "the kernel answers in the signed register encoding: 0, 1, else -errno"
    )]
    let ret = ret as i64;
    match ret {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Errno::from_syscall(ret)),
    }
}

/// Read the calling process's effective limit for resource `kind`
/// (`SyscallNumber::RLIMIT_GET`).
///
/// On success the kernel writes the encoded [`ResourceLimit`] into a local
/// buffer this wrapper decodes and returns. Reading one's own limit grants
/// no authority and needs no capability. The
/// kernel encodes a failure as a negative register (`-errno`, the standard
/// `abi-v1` convention); the wrapper surfaces it as `Err(-ret)` (the raw
/// negative value) and hides no error.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure, including
/// the case where the kernel returned a malformed limit (`soft > hard`),
/// which fails closed rather than yielding a usable value.
pub fn rlimit_get(kind: LimitKind) -> Result<ResourceLimit, i64> {
    let mut buf = [0u8; ResourceLimit::WIRE_LEN];
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `out` pointer against the caller's address space before writing
    // the encoded limit to it. `buf` is a live exclusive
    // local for the duration of the call, so the pointer denotes writable
    // memory the kernel may fill.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 errno-result encoding (0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_RLIMIT_GET, [u64::from(kind.as_u32()), ptr, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // The kernel reported success, so the buffer holds a well-formed encoded
    // limit. Defence in depth: decode validates `soft <= hard` and fails
    // closed, so a buggy kernel cannot hand back a malformed pair.
    ResourceLimit::decode(&buf).map_err(Errno::to_syscall)
}

/// Install the calling process's limit for resource `kind`
/// (`SyscallNumber::RLIMIT_SET`).
///
/// The wrapper encodes `value` into a local buffer the kernel reads. A
/// process may freely *lower* a bound, but *raising* a hard bound above the
/// inherited ceiling requires [`tairix_abi::CapabilityId::RLIMIT_RAISE`]. Returns `0` on success or `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`), the standard `abi-v1`
/// signed-result convention; the wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn rlimit_set(kind: LimitKind, value: ResourceLimit) -> i64 {
    let buf = value.encode();
    let ptr = buf.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `value` pointer against the caller's address space before reading
    // the encoded limit from it. `buf` is a live local
    // for the duration of the call, so the pointer denotes readable memory.
    let ret = unsafe { raw_syscall(NUM_RLIMIT_SET, [u64::from(kind.as_u32()), ptr, 0, 0, 0, 0]) };
    ret as i64
}

/// Read the system user database (`/System/Security/Users`) the kernel
/// loaded at boot into `buf` (`SyscallNumber::USERS_DB_READ`,
/// `plans/PI.md` P11), returning the number of bytes copied.
///
/// The copied bytes are the database's exact `users-v1` text, which the
/// caller parses with the fail-closed `tairix-users` parser. Gated
/// kernel-side on [`tairix_abi::CapabilityId::USERS_READ`] — only the
/// authentication principal (login) holds it; the wrapper adds no
/// authority. Sizing `buf` at the format's own
/// 64 KiB maximum (`tairix-users` `MAX_DB_LEN`) always suffices: a
/// buffer smaller than the database is refused whole — a credential
/// database is never truncated.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure: the
/// caller lacks the capability, no database is held (no root volume, or
/// the boot read refused the record — the caller fails closed and
/// refuses every login), or `buf` is too small.
pub fn users_db_read(buf: &mut [u8]) -> Result<usize, i64> {
    let len = buf.len() as u64;
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(buf, len)` pair against the caller's address space before
    // writing to it. `buf` is a live exclusive
    // `&mut [u8]` for the duration of the call, so the pair denotes
    // writable memory the kernel may fill.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe { raw_syscall(NUM_USERS_DB_READ, [ptr, len, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice in the caller, exactly as `stdin` clamps.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(buf.len()))
}

/// Apply one typed user/group administration request
/// (`SyscallNumber::USERS_ADMIN`, `plans/CAPABILITY_USE.md` CU4),
/// returning the response byte count written into `out` (`0` for a
/// mutating operation).
///
/// `req` carries one encoded
/// [`tairix_abi::users_admin::UsersAdminRequest`] record (built with
/// its `encode_into`, so both sides share one layout definition); a
/// list operation's response is written into `out` and decoded with
/// the matching `decode_user_list` / `decode_group_list`. Gated
/// kernel-side on [`tairix_abi::CapabilityId::USER_ADMIN`] — the
/// account-administration authority — with the finer never-widen /
/// last-administrator / format rules enforced in the kernel engine;
/// the wrapper adds no authority.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure: the
/// caller lacks the capability, the request is malformed, a rule
/// refused the edit, or `out` is too small for a list response.
pub fn users_admin(req: &[u8], out: &mut [u8]) -> Result<usize, i64> {
    let req_ptr = req.as_ptr() as usize as u64;
    let req_len = req.len() as u64;
    let out_ptr = out.as_mut_ptr() as usize as u64;
    let out_cap = out.len() as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space before
    // touching them. `req` is a live shared borrow and `out` a live
    // exclusive borrow for the duration of the call, so the pairs denote
    // readable and writable memory respectively.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_USERS_ADMIN, [req_ptr, req_len, out_ptr, out_cap, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice in the caller, exactly
    // as `users_db_read` clamps.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(out.len()))
}

/// Offer the kernel `hash`, the NT hash of the password just verified for
/// `uid` against the password record whose digest is `digest`
/// (`SyscallNumber::NTLM_CAPTURE`, `plans/SHARING.md` §2.3). Answers whether
/// it was kept: only for an active account whose SMB sign-in waits and whose
/// record is still that one. Gated kernel-side on
/// [`tairix_abi::CapabilityId::USERS_READ`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the caller lacks the
/// capability, an operand is unreadable, or the store could not be written.
pub fn ntlm_capture(
    uid: u32,
    digest: &[u8; tairix_abi::ntlm::PASSWORD_DIGEST_LEN],
    hash: &[u8; tairix_abi::ntlm::NT_HASH_LEN],
) -> Result<bool, i64> {
    let digest = digest.as_ptr() as usize as u64;
    let hash = hash.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both fixed-length operands against the caller's address space, and
    // both are live shared borrows for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_NTLM_CAPTURE, [u64::from(uid), digest, hash, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    Ok(ret != 0)
}

/// Verify the encoded [`tairix_abi::ntlm::NtlmVerifyRequest`] `request`,
/// writing the encoded [`tairix_abi::ntlm::NtlmVerified`] into `out` and
/// answering its length (`SyscallNumber::NTLM_VERIFY`, `plans/SHARING.md`
/// §2.4). Gated kernel-side on [`tairix_abi::CapabilityId::SMB_SERVE`]; the
/// answer carries the session key, which the caller erases once used.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): `Busy` while the account cools
/// down after wrong proofs, `PermissionDenied` for every other refusal, or a
/// malformed request or short `out`.
pub fn ntlm_verify(request: &[u8], out: &mut [u8]) -> Result<usize, i64> {
    let request_ptr = request.as_ptr() as usize as u64;
    let request_len = request.len() as u64;
    let out_ptr = out.as_mut_ptr() as usize as u64;
    let out_len = out.len() as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space before
    // touching them. `request` is a live shared borrow and `out` a live
    // exclusive borrow for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_NTLM_VERIFY,
            [request_ptr, request_len, out_ptr, out_len, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(out.len()))
}

/// Send `payload` to the IPC endpoint `endpoint`
/// (`SyscallNumber::IPC_SEND`).
///
/// The kernel resolves `endpoint` against the live named-port registry,
/// bounds the payload against the port's advertised maximum, copies it in
/// through the validated `copy_from_user` boundary, and enforces the
/// port's required send capability against the **caller's** effective set
/// before enqueueing — the wrapper adds no
/// authority. A spawned driver process uses this to report its
/// `register()` outcome back to the driver host on the reply endpoint
/// handed to it through its startup args (`PLAN.md` Stage 4.HW).
///
/// # Errors
///
/// The kernel's refusal, which a sender holding a payload its receiver must
/// not lose reads through [`tairix_abi::ipc::SendRefusal`]; the wrapper hides
/// none.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn ipc_send(endpoint: u64, payload: &[u8]) -> Result<(), Errno> {
    let ptr = payload.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before
    // reading it. `payload` is a live shared `&[u8]` for
    // the duration of the call, so the pair denotes readable memory.
    let ret = unsafe { raw_syscall(NUM_IPC_SEND, [endpoint, ptr, payload.len() as u64, 0, 0, 0]) };
    status(ret as i64)
}

/// Bind an asynchronous IPC message port owned by the calling task
/// (`SyscallNumber::PORT_BIND`) — the receive half of
/// [`ipc_send`]/[`ipc_recv`]: an app binds its window-event mailbox here,
/// then parks on it through a wait-set member of kind
/// [`tairix_abi::WaitSourceKind::Port`]. A sender whose message the bounded
/// mailbox refused parks on the other side of the same port, through
/// [`tairix_abi::WaitSourceKind::PortRoom`].
///
/// The kernel bounds `max_payload` and `per_sender` — the messages one sender
/// may have queued, paid for by that sender (fail-closed memory bounds) —
/// requires `CAP_IPC_BIND_PRIVILEGED` for a reserved well-known
/// id (squat protection), refuses an id that is already bound
/// (`AlreadyExists`), records the kernel-trusted caller as the port's
/// owner — the only task that may receive from it — and tears the port
/// down when that owner exits. The wrapper adds no authority.
///
/// Returns `0` on success or `-errno` (recover the [`tairix_abi::Errno`]
/// discriminant as `-ret`), the standard `abi-v1` signed-result
/// convention; the wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn port_bind(endpoint: u64, max_payload: usize, per_sender: usize) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; every argument is a
    // plain scalar the kernel validates — no user memory is named.
    let ret = unsafe {
        raw_syscall(
            NUM_PORT_BIND,
            [endpoint, max_payload as u64, per_sender as u64, 0, 0, 0],
        )
    };
    ret as i64
}

/// Admit the process instance serving call endpoint `server` as the only one
/// whose messages the caller's port `port` takes
/// (`SyscallNumber::PORT_ADMIT`), replacing any admitted before and
/// discarding whatever another instance had queued: a port whose id another
/// process can work out then cannot be filled by it.
///
/// # Errors
///
/// [`Errno::NotFound`] for an unbound port or endpoint, and
/// [`Errno::PermissionDenied`] for a port another process owns.
pub fn port_admit(port: u64, server: u64) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; both arguments are
    // plain scalars the kernel validates, and no user memory is named.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret = unsafe { raw_syscall(NUM_PORT_ADMIT, [port, server, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Tear down a port this process bound (`SyscallNumber::PORT_UNBIND`),
/// discarding whatever it still queues and returning what it was charged
/// against the `ipc-queue-bytes` limit.
///
/// # Errors
///
/// [`Errno::NotFound`] for an unbound port, and [`Errno::PermissionDenied`]
/// for a port another process owns.
pub fn port_unbind(port: u64) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the argument is a plain
    // scalar the kernel validates, and no user memory is named.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret = unsafe { raw_syscall(NUM_PORT_UNBIND, [port, 0, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Take down a call endpoint this process bound
/// (`SyscallNumber::CALL_DESTROY`): the grants naming it are revoked, each
/// call it holds fails, and its server's next receive answers
/// [`Errno::NotFound`].
///
/// # Errors
///
/// [`Errno::NotFound`] for an id nothing is bound to, and
/// [`Errno::PermissionDenied`] for an endpoint another process owns.
pub fn call_destroy(endpoint: u64) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the argument is a plain
    // scalar the kernel validates, and no user memory is named.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret = unsafe { raw_syscall(NUM_CALL_DESTROY, [endpoint, 0, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// A process-private message port, unbound when dropped.
///
/// The port registry is machine-wide, so a fixed well-known id would let
/// whichever process bound it first — a long-lived one above all — deny this
/// one its messages for the rest of the boot. A CSPRNG-drawn unreserved id has
/// no such contention: a sender learns it from this process, never by name.
#[derive(Debug)]
pub struct PrivatePort(u64);

impl PrivatePort {
    /// Bind a fresh port taking messages of up to `max_payload` bytes, at most
    /// `per_sender` of them queued from any one sender.
    ///
    /// # Errors
    ///
    /// The random source's refusal, the bind's own refusal (a port past the
    /// `ipc-queue-bytes` limit, malformed bounds), or [`Errno::AddressInUse`]
    /// once every drawn id clashed.
    pub fn bind(max_payload: usize, per_sender: usize) -> Result<Self, Errno> {
        draw_private_port(
            || {
                let mut bytes = [0u8; 8];
                random_fill(&mut bytes)?;
                Ok(u64::from_le_bytes(bytes))
            },
            |id| match port_bind(id, max_payload, per_sender) {
                ret if ret < 0 => Err(Errno::from_syscall(ret)),
                _ => Ok(()),
            },
        )
        .map(Self)
    }

    /// The port's id, which senders name.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.0
    }
}

impl Drop for PrivatePort {
    fn drop(&mut self) {
        let _ = port_unbind(self.0);
    }
}

/// Bind the first drawn id that is nobody's: not zero, reserved, nor named for a
/// process. Only a clash draws again, within a bounded budget; any other refusal is
/// the answer.
fn draw_private_port(
    mut draw: impl FnMut() -> Result<u64, Errno>,
    mut bind: impl FnMut(u64) -> Result<(), Errno>,
) -> Result<u64, Errno> {
    // Each draw is somebody's with a chance of about one in seven thousand, and
    // clashes with a live port hardly ever, so the budget covers both without
    // becoming a retry-until-it-works loop.
    const ATTEMPTS: usize = 8;
    for _ in 0..ATTEMPTS {
        let id = draw()?;
        if id == 0
            || tairix_abi::ipc::is_reserved_endpoint(id)
            || tairix_abi::ipc::port_namesake(id).is_some()
        {
            continue;
        }
        match bind(id) {
            Ok(()) => return Ok(id),
            Err(Errno::AlreadyExists) => {}
            Err(err) => return Err(err),
        }
    }
    Err(Errno::AddressInUse)
}

/// Receive the oldest delivered message from a port this task bound
/// (`SyscallNumber::IPC_RECV`), copying the payload into `buf` and the
/// sender's kernel-attested [`tairix_abi::Origin`] wire image —
/// snapshotted at send time, never the sender's claim — into
/// `sender_out`, so the caller authenticates each message's principal
/// fail-closed (decode with [`tairix_abi::Origin::from_bytes`]).
///
/// Only the port's owner may receive; the kernel owner-gates every drain.
/// Returns the payload length on success. An empty mailbox is the
/// retryable `WouldBlock` — the caller parks on its wait-set, never a
/// poll loop — and a buffer smaller than the queued message is refused
/// with `BufferTooSmall`, leaving the message queued for a retry.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure; the
/// wrapper hides no error.
pub fn ipc_recv(
    endpoint: u64,
    buf: &mut [u8],
    sender_out: &mut [u8; tairix_abi::ORIGIN_WIRE_LEN],
) -> Result<usize, i64> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    let sender_ptr = sender_out.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space before
    // writing. `buf` and `sender_out` are live exclusive borrows for the
    // duration of the call, so both pairs denote writable memory.
    let ret = unsafe {
        raw_syscall(
            NUM_IPC_RECV,
            [endpoint, ptr, buf.len() as u64, sender_ptr, 0, 0],
        )
    };
    #[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 signed-result encoding.
    let signed = ret as i64;
    if signed < 0 {
        return Err(signed);
    }
    // A count the address width cannot hold is refused, never truncated
    // into a shorter, decodable-looking record.
    usize::try_from(signed).map_err(|_| -i64::from(tairix_abi::Errno::LengthOutOfRange as i32))
}

/// Resolve a published port name to its live IPC endpoint id
/// (`SyscallNumber::PORT_RESOLVE`), returning the endpoint to pass to
/// [`ipc_send`], or the raw negative kernel result (`-errno`) on failure:
/// a malformed name, or no port published under it (`NotFound`).
///
/// Resolution grants nothing — every send to the returned endpoint is
/// still capability-checked kernel-side; the wrapper adds no authority.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 signed-result encoding (value, else -errno).
pub fn port_resolve(name: &[u8]) -> i64 {
    let ptr = name.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space and the
    // port-name grammar before consulting the registry. `name` is a live
    // shared `&[u8]` for the duration of the call, so the pair denotes
    // readable memory.
    let ret = unsafe { raw_syscall(NUM_PORT_RESOLVE, [ptr, name.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// Read the discovered hardware tree the kernel built at boot into `buf`
/// (`SyscallNumber::HW_TREE_READ`),
/// returning the number of bytes copied.
///
/// The copied bytes are a [`tairix_abi::HwTreeHeader`] (the store's
/// current generation and the node count) followed by that many
/// [`tairix_abi::HwNode`] records, which the caller decodes with the
/// fail-closed `from_bytes` parsers. The generation in the header is the
/// value to pass to [`hw_tree_wait`] to block until the tree next changes.
/// Gated kernel-side on [`tairix_abi::CapabilityId::SYSINFO_HW`] — the
/// privileged global hardware view; the
/// wrapper adds no authority.
///
/// The whole inventory is copied or none: a buffer smaller than the
/// snapshot is refused with `BufferTooSmall` rather than truncated, so the caller grows `buf` and retries (the node
/// count is a discovered capacity, not a fixed ceiling).
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure: the
/// caller lacks the capability, no hardware-tree store is wired
/// (`NotImplemented`), or `buf` is too small (`BufferTooSmall`).
pub fn hw_tree_read(buf: &mut [u8]) -> Result<usize, i64> {
    let len = buf.len() as u64;
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(buf, len)` pair against the caller's address space before
    // writing to it. `buf` is a live exclusive
    // `&mut [u8]` for the duration of the call, so the pair denotes
    // writable memory the kernel may fill.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe { raw_syscall(NUM_HW_TREE_READ, [ptr, len, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice in the caller, exactly as `users_db_read` clamps.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(buf.len()))
}

/// Block until the discovered hardware tree changes past
/// `last_generation` (`SyscallNumber::HW_TREE_WAIT` —
/// reactive re-match and hotplug).
///
/// `last_generation` is the generation the caller last observed through
/// [`hw_tree_read`]'s header; `timeout_ns` bounds the wait
/// ([`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS) for none). The kernel blocks the
/// caller cooperatively until the store's generation differs — a node was
/// seeded, appended, or removed — then returns `0`, so the caller
/// re-reads the tree and re-matches. Gated kernel-side on
/// [`tairix_abi::CapabilityId::SYSINFO_HW`], the same privilege as reading
/// the tree; the wrapper adds no authority.
///
/// Returns `0` once the tree has changed, or `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`): `-TimedOut` if the
/// deadline elapses first, or `-NotImplemented` if no hardware-tree store
/// is wired. The wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn hw_tree_wait(last_generation: u64, timeout_ns: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. Both
    // arguments are scalars; the call reads no caller memory.
    let ret = unsafe { raw_syscall(NUM_HW_TREE_WAIT, [last_generation, timeout_ns, 0, 0, 0, 0]) };
    ret as i64
}

/// This process's hash key, drawn from the platform CSPRNG on first use and
/// published for the program's lifetime.
///
/// One key per process, so a container's bucket layout in one process is not
/// probeable from another. Every hash in a program over input an attacker can
/// choose takes its key from here rather than drawing its own, so a program
/// has exactly one.
///
/// Drawn on demand rather than at `_start`: most programs never hash
/// attacker-chosen input, and a syscall in every program's entry path to
/// serve the ones that do is a cost the whole system pays for a few. The key
/// is still unpredictable and still published exactly once — only the moment
/// it is drawn is the first time it is wanted.
///
/// `None` when the platform CSPRNG has no key to give (a port whose entropy
/// source could not seed the reserve). The draw is non-blocking, so a program
/// never parks here. Two threads racing the first call may both draw; one
/// publication wins and both see it.
#[must_use]
pub fn hash_seed() -> Option<tairix_hash::HashSeed> {
    if let Some(key) = tairix_hash::published() {
        return Some(key);
    }
    let mut key = Wiped::<{ tairix_hash::HashSeed::LEN }>::new();
    if random_get(&mut key[..], RandomFlags::NON_BLOCKING).unwrap_or(0) == key.len() {
        let _ = tairix_hash::publish(tairix_hash::HashSeed::from_bytes(*key));
    }
    tairix_hash::published()
}

/// Fill all of `buf` with CSPRNG output from the kernel random subsystem,
/// waiting through a due reseed.
///
/// The one draw a program takes randomness through, so none can proceed on
/// bytes the kernel did not write: a key, nonce, or identifier either comes
/// back whole or not at all. A buffer longer than
/// [`tairix_abi::RANDOM_REQUEST_MAX_BYTES`] is drawn in turns. The draw adds
/// no authority: unprivileged callers may take random bytes.
///
/// # Errors
///
/// [`tairix_abi::Errno::EntropyNotReady`] when the kernel has no secure
/// bytes to give — its generator never seeded — or served a short draw;
/// otherwise the kernel's own refusal. `buf` must not be used then.
pub fn random_fill(buf: &mut [u8]) -> Result<(), tairix_abi::Errno> {
    for chunk in buf.chunks_mut(tairix_abi::RANDOM_REQUEST_MAX_BYTES) {
        let drawn =
            random_get(chunk, RandomFlags::empty()).map_err(tairix_abi::Errno::from_syscall)?;
        if drawn != chunk.len() {
            return Err(tairix_abi::Errno::EntropyNotReady);
        }
    }
    Ok(())
}

/// Draw CSPRNG output into `buf` (`SyscallNumber::RANDOM_GET`), returning the
/// count the kernel wrote: the raw syscall beneath [`random_fill`] and the
/// non-blocking [`hash_seed`] draw.
///
/// With [`RandomFlags::empty`] the draw blocks through a required reseed once
/// the generator is initialised; with [`RandomFlags::NON_BLOCKING`] it
/// returns `-EntropyNotReady` rather than waiting.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`).
fn random_get(buf: &mut [u8], flags: RandomFlags) -> Result<usize, i64> {
    let len = buf.len() as u64;
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(buf, len)` pair against the caller's address space before
    // writing to it. `buf` is a live exclusive `&mut [u8]` for the
    // duration of the call, so the pair denotes writable memory the kernel
    // may fill.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_RANDOM_GET, [ptr, len, u64::from(flags.bits()), 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice in the caller.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(buf.len()))
}

/// Block until the system user database leaves its *pending*
/// (still-being-unlocked) state (`SyscallNumber::USERS_DB_WAIT`, `plans/PI.md` P11 — the reactive companion to
/// [`users_db_read`]).
///
/// Under design B `login` is spawned before the in-kernel unlock kthread
/// mounts the root, so an early [`users_db_read`] reports
/// `WouldBlock` — the live-but-not-ready signal. Rather than re-reading in
/// a yield loop (a busy spin that audited one ERROR per poll), the caller blocks here: the kernel parks it off the run queue and
/// wakes it the instant the unlock reaches a terminal outcome (a database is
/// installed, or the unlock gives up), so the next [`users_db_read`] returns
/// the database or the inert `NotImplemented`. `timeout_ns` bounds the wait
/// ([`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS) for none). Gated kernel-side on
/// [`tairix_abi::CapabilityId::USERS_READ`], the same privilege as reading
/// the database; the wrapper adds no authority.
///
/// Returns `0` once the database is no longer pending (the caller re-reads
/// and re-classifies it), or `-errno` (recover the [`tairix_abi::Errno`]
/// discriminant as `-ret`): `-TimedOut` if the deadline elapses first. The
/// wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn users_db_wait(timeout_ns: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. The single
    // argument is a scalar; the call reads no caller memory.
    let ret = unsafe { raw_syscall(NUM_USERS_DB_WAIT, [timeout_ns, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Make a synchronous capability-checked call to the kernel-owned IPC call
/// endpoint `endpoint`: post `request`, block until the reply arrives, and
/// copy it into `reply` (`SyscallNumber::IPC_CALL`;
/// Design D D2b). Returns the number of reply bytes written.
///
/// The kernel enforces the endpoint's required send capability against the
/// caller before posting (no ambient authority), copies
/// `request` in and the reply out through the validated boundary, and blocks
/// the caller cooperatively until the reply arrives, never busy-spinning. The first consumer is the reactive device manager
/// reading the read-only `/System` driver store over
/// [`tairix_abi::driver_store::DRIVER_STORE_ENDPOINT`].
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`) on failure: a missing
/// send capability (`PermissionDenied`), an unknown or destroyed endpoint
/// (`NotFound`), an oversize request (`MessageTooLarge`), a reply larger than
/// `reply` (`BufferTooSmall`), or no call-endpoint registry wired
/// (`NotImplemented`). The wrapper hides no error.
pub fn ipc_call(endpoint: u64, request: &[u8], reply: &mut [u8]) -> Result<usize, i64> {
    let req_ptr = request.as_ptr() as usize as u64;
    let reply_ptr = reply.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(ptr, len)` pairs against the caller's address space before
    // touching them. `request` is a live shared `&[u8]`
    // and `reply` a live exclusive `&mut [u8]` for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_IPC_CALL,
            [
                endpoint,
                req_ptr,
                request.len() as u64,
                reply_ptr,
                reply.len() as u64,
                0,
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice in the caller, exactly as `hw_tree_read` clamps.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(reply.len()))
}

/// Post `request` to the call endpoint `endpoint` **without blocking**, arming
/// a per-request deadline, and return the ticket correlating its reply
/// (`SyscallNumber::CALL_POST`; `plans/FIX-IO.md` IO1 — the asynchronous half
/// of [`ipc_call`]).
///
/// `deadline_ns` is the relative timeout after which [`call_reap`] reports a
/// timeout, or [`tairix_abi::NO_TIMEOUT_NS`]. The caller multiplexes many
/// outstanding requests on a wait-set ([`waitset_ctl`] with
/// [`tairix_abi::WaitSourceKind::CallReply`]) and reaps each with
/// [`call_reap`], so one wedged device never parks the caller (the head-of-line
/// freedom a single blocking [`ipc_call`] cannot give).
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): a missing send capability
/// (`PermissionDenied`), an unknown or destroyed endpoint (`NotFound`), an
/// oversize request (`MessageTooLarge`), an endpoint already holding as many
/// calls as it takes (`WouldBlock`, which may be retried), or a faulting
/// pointer (`BadAddress`).
pub fn call_post(endpoint: u64, request: &[u8], deadline_ns: u64) -> Result<u64, i64> {
    let req_ptr = request.as_ptr() as usize as u64;
    let mut ticket: u64 = 0;
    let ticket_ptr = core::ptr::addr_of_mut!(ticket) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // request `(ptr, len)` pair and the `ticket_out` pointer against the
    // caller's address space before touching them. `request` is a live shared
    // `&[u8]` and `ticket` a live local for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_POST,
            [
                endpoint,
                req_ptr,
                request.len() as u64,
                ticket_ptr,
                deadline_ns,
                0,
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    Ok(ticket)
}

/// Reap the reply to a request posted with [`call_post`], **without blocking**
/// (`SyscallNumber::CALL_REAP`; `plans/FIX-IO.md` IO1). Returns the number of
/// reply bytes copied into `reply`.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the reply is still pending
/// (`WouldBlock`), the deadline elapsed (`TimedOut` — the ticket is retired),
/// the endpoint has gone (`BrokenPipe`, for any ticket — a reap of
/// [`tairix_abi::CALL_TICKET_NONE`] is how a caller asks), a cancelled or
/// foreign ticket (`NotFound`), or a reply larger than `reply`
/// (`BufferTooSmall`). The wrapper hides no error, so the caller
/// distinguishes "retry" (`WouldBlock`) from "fail closed" (the rest).
pub fn call_reap(endpoint: u64, ticket: u64, reply: &mut [u8]) -> Result<usize, i64> {
    let reply_ptr = reply.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // reply `(ptr, len)` pair against the caller's address space before writing
    // it. `reply` is a live exclusive `&mut [u8]` for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_REAP,
            [endpoint, ticket, reply_ptr, reply.len() as u64, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer, exactly as
    // [`ipc_call`] does.
    #[allow(clippy::cast_possible_truncation)] // usize == u64 on every native target; the count is clamped to `reply.len()`.
    #[allow(clippy::cast_sign_loss)] // The negative (`-errno`) case returns early above.
    Ok((ret as usize).min(reply.len()))
}

/// Withdraw one outstanding request posted with [`call_post`]
/// (`SyscallNumber::CALL_CANCEL`; `plans/FIX-IO.md` IO1). Returns `0` if the
/// caller's call was cancelled.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): a foreign, unknown, or
/// already-completed ticket (`NotFound`), or an unknown endpoint (`NotFound`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn call_cancel(endpoint: u64, ticket: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the call reads no caller
    // memory (both arguments are scalars).
    let ret = unsafe { raw_syscall(NUM_CALL_CANCEL, [endpoint, ticket, 0, 0, 0, 0]) };
    ret as i64
}

/// Await the reply to the call `ticket` posted to `endpoint`, copying it into
/// `reply` (`SyscallNumber::CALL_AWAIT`): the thread parks until that call
/// alone is answered, its deadline passes, or the endpoint ends.
///
/// # Errors
///
/// [`Errno::TimedOut`] once the call's deadline passes unanswered,
/// [`Errno::BrokenPipe`] for an endpoint that ended, [`Errno::NotFound`] for
/// a ticket this process does not hold, [`Errno::BufferTooSmall`] for a reply longer than `reply`
/// (the reply is then gone), [`Errno::Busy`] when another of the process's
/// threads awaits the call already, and [`Errno::Interrupted`] once the
/// process is being killed.
pub fn call_await(endpoint: u64, ticket: u64, reply: &mut [u8]) -> Result<usize, Errno> {
    let reply_ptr = reply.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // reply `(ptr, len)` pair against the caller's address space before writing
    // it. `reply` is a live exclusive `&mut [u8]` for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-or-errno encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_AWAIT,
            [endpoint, ticket, reply_ptr, reply.len() as u64, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    // Defence in depth: clamp the kernel's count to the buffer, exactly as
    // [`ipc_call`] does.
    #[allow(clippy::cast_possible_truncation)] // usize == u64 on every native target; the count is clamped to `reply.len()`.
    #[allow(clippy::cast_sign_loss)] // The negative (`-errno`) case returns early above.
    Ok((ret as usize).min(reply.len()))
}

/// Call `endpoint` with `request`, its answer copied into `reply` within
/// `deadline_ns`: [`call_post`], then [`call_await`].
///
/// A timed-out call says nothing of what the server did: one still queued at
/// its deadline was never received, one in service may have been carried out.
///
/// # Errors
///
/// The post's refusal, or [`call_await`]'s.
pub fn call_within(
    endpoint: u64,
    request: &[u8],
    reply: &mut [u8],
    deadline_ns: u64,
) -> Result<usize, Errno> {
    let ticket = call_post(endpoint, request, deadline_ns).map_err(Errno::from_syscall)?;
    call_await(endpoint, ticket, reply)
}

/// Emit one pre-encoded diagnostic [`tairix_abi::LogRecordRef`] wire image to
/// the kernel's diagnostic log sink (`SyscallNumber::LOG_EMIT`).
///
/// Most callers use the higher-level [`LogSink`] rather than this raw form.
/// The kernel verifies the caller holds `CAP_LOG_EMIT`, copies and fully
/// validates the record, and emits it through the same sink it routes its own
/// records through (the serial UART on a debug build, the video console on
/// release), attributing it to the calling task.
///
/// Returns `0` on success, or the raw negative kernel result (`-errno`): a
/// missing `CAP_LOG_EMIT` (`PermissionDenied`), a malformed or oversize
/// record (`LengthOutOfRange` / `OutOfRange`), or a faulting pointer
/// (`BadAddress`). The wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn log_emit(record: &[u8]) -> i64 {
    let ptr = record.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(ptr, len)` pair against the caller's address space before reading
    // it. `record` is a live shared `&[u8]` for the
    // duration of the call.
    let ret = unsafe { raw_syscall(NUM_LOG_EMIT, [ptr, record.len() as u64, 0, 0, 0, 0]) };
    ret as i64
}

/// Clamp `s` to at most `max` bytes at a UTF-8 character boundary.
///
/// The diagnostic log is best-effort: rather than drop a
/// whole record whose message or field exceeds the `abi-v1` bound, [`LogSink`]
/// trims it to the largest valid prefix so the line still reaches the log.
fn clamp_utf8(s: &str, max: usize) -> &str {
    &s[..s.floor_char_boundary(max)]
}

/// The first event id of the range `lib/rt` owns.
pub const RT_RANGE_START: u32 = tairix_log::registry::RT.start();
/// One past the last event id of the range `lib/rt` owns.
pub const RT_RANGE_END: u32 = tairix_log::registry::RT.end();

/// The event the runtime records when a program dies in its panic handler.
///
/// The report goes to `stderr` too, but a program whose stderr has no reader —
/// a service, or a graphical session whose console is the very screen it is
/// compositing over — would otherwise die leaving nothing but an exit status,
/// and the reason has to land somewhere a user can find it.
pub const PANIC_REPORTED: tairix_log::EventId = tairix_log::EventId(26_000);

/// The event the runtime records when a program ends because an allocation it
/// could not do without failed, reported on the same two channels as a panic.
pub const OUT_OF_MEMORY_REPORTED: tairix_log::EventId = tairix_log::EventId(26_001);

/// A [`tairix_log::Sink`] that marshals each structured event to the kernel's
/// diagnostic log sink through [`log_emit`].
///
/// This is how a first-party service routes its `tairix_log` diagnostics to
/// the system log — the serial UART on a debug build — instead of writing
/// them to `stderr` (fd 2), which on a framebuffer-console board lands on the
/// screen rather than the captured serial line. The
/// emitting task must hold `CAP_LOG_EMIT`; without it the kernel refuses the
/// call and the record is dropped (the sink is best-effort and never panics).
///
/// A message or field that exceeds the `abi-v1` record bounds is clamped to
/// the largest valid prefix so an over-long record still reaches the log
/// rather than being discarded whole. A record carrying more than
/// [`tairix_abi::LOG_FIELDS_MAX`] fields keeps as many as will fit and spends
/// the last slot on a `fields_dropped` count, so the loss is *stated* — a
/// diagnostic that quietly shed its trailing fields reads as complete and
/// sends the reader looking in the wrong place.
#[derive(Debug, Default, Copy, Clone)]
pub struct LogSink;

/// Marshal `event`'s fields into the `(key, value)` pairs the record encoder
/// takes, returning how many slots of `pairs` are populated.
///
/// Keys and string values are clamped to their `abi-v1` bound so an over-long
/// one still encodes rather than dropping the record whole. A record carrying
/// more than [`tairix_abi::LOG_FIELDS_MAX`] fields keeps as many as will fit
/// and spends the last slot on a `fields_dropped` count: a diagnostic that
/// quietly shed its trailing fields reads as complete and sends the reader
/// looking in the wrong place.
fn marshal_log_fields<'e>(
    event: &tairix_log::Event<'e>,
    pairs: &mut [(&'e str, tairix_abi::FieldValue<'e>)],
) -> usize {
    let bound = pairs.len();
    let over = event.fields.len() > bound;
    let kept = if over {
        bound.saturating_sub(1)
    } else {
        event.fields.len()
    };
    for (slot, field) in pairs.iter_mut().zip(event.fields.iter()).take(kept) {
        let value = match field.value {
            tairix_abi::FieldValue::Str(s) => {
                tairix_abi::FieldValue::Str(clamp_utf8(s, tairix_abi::LOG_FIELD_TEXT_MAX))
            }
            other => other,
        };
        *slot = (clamp_utf8(field.key, tairix_abi::LOG_FIELD_KEY_MAX), value);
    }
    if !over {
        return kept;
    }
    let dropped = event.fields.len().saturating_sub(kept);
    match pairs.get_mut(kept) {
        Some(slot) => {
            *slot = (
                "fields_dropped",
                tairix_abi::FieldValue::UnsignedInt(dropped as u64),
            );
            kept + 1
        }
        None => kept,
    }
}

impl tairix_log::Sink for LogSink {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        let mut pairs: [(&str, tairix_abi::FieldValue<'_>); tairix_abi::LOG_FIELDS_MAX] =
            [("", tairix_abi::FieldValue::Null); tairix_abi::LOG_FIELDS_MAX];
        let field_count = marshal_log_fields(event, &mut pairs);
        let message = clamp_utf8(event.message, tairix_abi::LOG_MESSAGE_MAX);

        let mut buf = [0u8; tairix_abi::LOG_RECORD_MAX];
        if let Ok(len) = tairix_abi::encode_log_record(
            &mut buf,
            event.level.as_u8(),
            event.id.0,
            message,
            &pairs[..field_count],
        ) {
            // Best-effort: a refused or faulting emit drops the record rather
            // than surfacing an error a `Sink` cannot return.
            let _ = log_emit(&buf[..len]);
        }
    }
}

/// Create and register a kernel-owned synchronous call endpoint the calling
/// task then *serves* (`SyscallNumber::CALL_CREATE`;
/// Design D D3 — the server half of [`ipc_call`]).
///
/// `endpoint` is the well-known id callers name in [`ipc_call`]; `send_caps`
/// is the capability a caller must hold to post and `recv_caps` the
/// capability this task must hold to [`call_recv`]/[`call_reply`];
/// `max_request`/`max_reply` bound its payloads and `per_sender` the calls one
/// caller may have waiting on the server, each paid for by its caller. Binding a
/// restricted-sender endpoint (non-empty `send_caps`) — or any **reserved**
/// well-known service id ([`tairix_abi::ipc::is_reserved_endpoint`], which a
/// squatter could otherwise claim ahead of the service) — requires
/// `CAP_IPC_BIND_PRIVILEGED`, enforced kernel-side.
///
/// Returns `0` on success, or the raw negative kernel result (`-errno`): a
/// missing bind capability (`PermissionDenied`), an id already bound
/// (`AlreadyExists`), oversize bounds (`LengthOutOfRange`), or no
/// call-endpoint registry wired (`NotImplemented`). The wrapper hides no
/// error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn call_create(
    endpoint: u64,
    send_caps: &tairix_caps::CapabilitySet,
    recv_caps: &tairix_caps::CapabilitySet,
    max_request: usize,
    max_reply: usize,
    per_sender: usize,
) -> i64 {
    // Marshal both capability sets to their fixed `WIRE_LEN` images on the
    // stack and hand the kernel their pointers; the kernel copies them in
    // through the validated boundary.
    let send_bytes = send_caps.to_le_bytes();
    let recv_bytes = recv_caps.to_le_bytes();
    let send_ptr = send_bytes.as_ptr() as usize as u64;
    let recv_ptr = recv_bytes.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `CapabilitySet` pointers against the caller's address space before
    // reading them. `send_bytes`/`recv_bytes` live for the
    // duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_CREATE,
            [
                endpoint,
                send_ptr,
                recv_ptr,
                max_request as u64,
                max_reply as u64,
                per_sender as u64,
            ],
        )
    };
    ret as i64
}

/// Receive the next request posted to a call endpoint this task owns,
/// blocking until one arrives (`SyscallNumber::CALL_RECV`;
/// Design D D3 — the server-side receive half).
///
/// On success the request payload is copied into `buf`, the per-call ticket
/// (to answer with [`call_reply`]) is written to `ticket_out`, and the number
/// of request bytes is returned. The kernel parks the caller cooperatively
/// until a request is posted, never busy-spinning.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`): a request larger than
/// `buf` (`BufferTooSmall`, left queued), a missing receive capability or a
/// foreign endpoint (`PermissionDenied`), or an unknown/destroyed endpoint
/// (`NotFound`). The wrapper hides no error.
pub fn call_recv(endpoint: u64, buf: &mut [u8], ticket_out: &mut u64) -> Result<usize, i64> {
    call_recv_with_flags(
        endpoint,
        buf,
        ticket_out,
        tairix_abi::CallRecvFlags::empty(),
    )
}

/// Receive the next request posted to a call endpoint this task owns,
/// **without blocking** (`SyscallNumber::CALL_RECV` with
/// [`tairix_abi::CallRecvFlags::NON_BLOCKING`]).
///
/// The mode a wait-set-driven event loop uses after a member endpoint
/// reported ready: the readiness peek is not a guarantee — the queued call
/// may have been cancelled because its poster exited — and a loop serving
/// several sources must never park on one of them. On success the request
/// payload is copied into `buf`, the per-call ticket is written to
/// `ticket_out`, and the number of request bytes is returned.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`): an empty queue
/// (`WouldBlock` — benign for an event loop, simply nothing to service), a
/// request larger than `buf` (`BufferTooSmall`, left queued), a missing
/// receive capability or a foreign endpoint (`PermissionDenied`), or an
/// unknown/destroyed endpoint (`NotFound`). The wrapper hides no error.
pub fn call_recv_nonblock(
    endpoint: u64,
    buf: &mut [u8],
    ticket_out: &mut u64,
) -> Result<usize, i64> {
    call_recv_with_flags(
        endpoint,
        buf,
        ticket_out,
        tairix_abi::CallRecvFlags::NON_BLOCKING,
    )
}

/// A call taken off a served endpoint's queue: its ticket, and the bytes of
/// its request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ServedCall {
    /// The ticket [`call_reply`] answers it with.
    pub ticket: u64,
    /// Request bytes copied into the buffer.
    pub len: usize,
}

/// Take the call a wait set reported ready on `endpoint`, or [`None`] when it
/// is already gone.
///
/// Readiness is a peek, and a queued call whose poster exits is withdrawn, so
/// a loop serving several sources must take without parking: parked here it
/// would stop serving every other source until some later call arrived.
///
/// # Errors
///
/// The kernel's refusal: `BufferTooSmall` (the call stays queued),
/// `PermissionDenied`, or `NotFound` for an endpoint that is gone.
pub fn call_recv_ready(endpoint: u64, buf: &mut [u8]) -> Result<Option<ServedCall>, Errno> {
    let mut ticket = 0;
    match call_recv_nonblock(endpoint, buf, &mut ticket) {
        Ok(len) => Ok(Some(ServedCall { ticket, len })),
        Err(ret) => match Errno::from_syscall(ret) {
            Errno::WouldBlock => Ok(None),
            refusal => Err(refusal),
        },
    }
}

/// The one `CALL_RECV` invocation both receive modes share.
fn call_recv_with_flags(
    endpoint: u64,
    buf: &mut [u8],
    ticket_out: &mut u64,
    flags: tairix_abi::CallRecvFlags,
) -> Result<usize, i64> {
    let buf_ptr = buf.as_mut_ptr() as usize as u64;
    let ticket_ptr = core::ptr::from_mut::<u64>(ticket_out) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both pointers against the caller's address space before touching them. `buf` is a live exclusive `&mut [u8]` and
    // `ticket_out` a live `&mut u64` for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_RECV,
            [
                endpoint,
                buf_ptr,
                buf.len() as u64,
                ticket_ptr,
                u64::from(flags.bits()),
                0,
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(buf.len()))
}

/// Answer one received call on an endpoint this task owns, releasing the
/// blocked caller (`SyscallNumber::CALL_REPLY`; Design D D3
/// — the server-side reply half).
///
/// `ticket` is the value [`call_recv`] wrote; `reply` is the reply payload.
/// Returns `0` on success, or the raw negative kernel result (`-errno`): a
/// reply larger than the endpoint's `max_reply` (`MessageTooLarge`), an
/// unknown or already-answered ticket or unknown endpoint (`NotFound`), or a
/// missing receive capability / foreign endpoint (`PermissionDenied`). The
/// wrapper hides no error. The answer lands in the room its call was posted
/// with, so it is never refused for memory.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn call_reply(endpoint: u64, ticket: u64, reply: &[u8]) -> i64 {
    let reply_ptr = reply.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // reply `(ptr, len)` pair against the caller's address space before
    // reading it. `reply` is a live shared `&[u8]` for the
    // duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_REPLY,
            [endpoint, ticket, reply_ptr, reply.len() as u64, 0, 0],
        )
    };
    ret as i64
}

/// Read the kernel-attested [`tairix_abi::Origin`] of the caller whose
/// in-service call this server is currently handling
/// (`SyscallNumber::CALL_PEER_ORIGIN`; P-C).
///
/// `endpoint` is a call endpoint this task owns; `ticket` is the value a prior
/// [`call_recv`] returned for a call still in service. On success the caller's
/// attested origin wire image is copied into `out` and its byte length
/// returned; decode it with [`tairix_abi::Origin::from_bytes`]. The origin is
/// filled by the kernel from the posting task's own state, so a caller cannot
/// forge it.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`): a buffer shorter than
/// [`tairix_abi::ORIGIN_WIRE_LEN`] (`BufferTooSmall`), a missing receive
/// capability or a foreign endpoint (`PermissionDenied`), or an unknown
/// endpoint or a ticket not in service (`NotFound`). The wrapper hides no
/// error.
pub fn call_peer_origin(endpoint: u64, ticket: u64, out: &mut [u8]) -> Result<usize, i64> {
    let out_ptr = out.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `out` is a live exclusive `&mut [u8]` for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_PEER_ORIGIN,
            [endpoint, ticket, out_ptr, out.len() as u64, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(out.len()))
}

/// The kernel-attested [`Origin`] of the caller whose call `ticket` names on
/// `endpoint`, decoded: [`call_peer_origin`] as the twin of [`self_origin`],
/// the one way a server learns who it is serving.
///
/// # Errors
///
/// The kernel's refusal as [`call_peer_origin`] reports it, or a record that
/// does not decode — which a correct kernel never produces, and which fails
/// closed rather than yielding an identity.
pub fn peer_origin(endpoint: u64, ticket: u64) -> Result<Origin, Errno> {
    let mut buf = [0u8; ORIGIN_WIRE_LEN];
    let len = call_peer_origin(endpoint, ticket, &mut buf).map_err(Errno::from_syscall)?;
    Origin::from_bytes(buf.get(..len).ok_or(Errno::BufferTooSmall)?)
}

/// The kernel-attested [`Origin`] of the live child this process spawned as
/// `pid` (`SyscallNumber::CHILD_ORIGIN`), decoded: how a parent learns who its
/// own child is, as [`peer_origin`] is how a server learns whom it serves.
///
/// `pid` names that child until this process reaps it, so the answer is never
/// a later holder's. It is read from the child's own record: until the child's
/// program is verified it carries no app identity and no capabilities.
///
/// # Errors
///
/// [`Errno::NotFound`] for any `pid` that is not a live child of this process —
/// another's, exited, reaped or never drawn alike — or a record that does not
/// decode, which a correct kernel never produces.
pub fn child_origin(pid: i64) -> Result<Origin, Errno> {
    let mut buf = [0u8; ORIGIN_WIRE_LEN];
    let out_ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `buf` is a live exclusive local for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_CHILD_ORIGIN,
            [i64_arg(pid), out_ptr, buf.len() as u64, 0, 0, 0],
        )
    };
    let len = count_result(ret, buf.len()).map_err(Errno::from_syscall)?;
    Origin::from_bytes(buf.get(..len).ok_or(Errno::BufferTooSmall)?)
}

/// Move the `len`-byte region at `base` of this process's sandboxed child
/// `compiler`, code it wrote there, into its sandboxed child `target`,
/// read-execute at a kernel-chosen address, and answer that address
/// (`SyscallNumber::CODE_INSTALL`).
///
/// The region leaves the compiler as it arrives in the target, every CPU's
/// instruction fetch made to see it first, and is never writable there; the
/// target gives it back with [`mem_unmap`]. The compiler's first install pairs
/// it with `target` for the rest of its life.
///
/// # Errors
///
/// As the syscall documents: [`Errno::NotFound`] for a pid that is no live
/// child or a range that is not the compiler's written anonymous memory,
/// [`Errno::PermissionDenied`] for a child that is not sandboxed, one child
/// named twice or a compiler paired elsewhere, and [`Errno::OutOfMemory`] when
/// the target's code window is full, every one of them leaving the compiler's
/// range as it was.
pub fn code_install(compiler: i64, target: i64, base: u64, len: usize) -> Result<u64, Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke. Every argument is a
    // scalar the kernel validates; `base` names memory of the compiler's,
    // never of this process.
    let ret = unsafe {
        raw_syscall(
            NUM_CODE_INSTALL,
            [i64_arg(compiler), i64_arg(target), base, len as u64, 0, 0],
        )
    };
    Errno::syscall_result(ret.cast_signed())
}

/// Read the kernel's wall-clock time and its provenance state
/// (`SyscallNumber::WALL_TIME_GET`; P-D).
///
/// Returns a [`WallClockReading`] — an absolute [`Time64`] instant plus a
/// [`WallTimeState`] saying how trustworthy it is. Unprivileged, like
/// [`clock_get`]. Before a trusted source has set the clock the reading is
/// the Unix epoch tagged [`WallTimeState::Unset`]; ordering must always rest
/// on the monotonic [`clock_get`], never on this value.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`): the kernel writes the
/// reading into a stack buffer here, so the only failures are a clock that is
/// not wired (`NotImplemented`) or a malformed decode (`OutOfRange` /
/// `BufferTooSmall`, which a correct kernel never produces). The wrapper
/// hides no error.
pub fn wall_time() -> Result<WallClockReading, i64> {
    let mut buf = [0u8; WallClockReading::WIRE_LEN];
    let out_ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `buf` is a live exclusive local for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_WALL_TIME_GET, [out_ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // The kernel returns the wire length; decode it (fail closed on a
    // malformed image — never inventing a time).
    WallClockReading::from_bytes(&buf).map_err(Errno::to_syscall)
}

/// Set the kernel's wall-clock time from a trusted source
/// (`SyscallNumber::WALL_TIME_SET`; P-D).
///
/// `time` is the absolute [`Time64`] instant and `state` is the provenance to
/// record — [`WallTimeState::Firmware`], [`WallTimeState::Trusted`], or
/// [`WallTimeState::Adjusted`] (passing [`WallTimeState::Unset`] is rejected).
/// The monotonic clock is unaffected; only the wall offset and state change.
/// Carries `CAP_TIME_SET` (enforced kernel-side).
///
/// Returns `0` on success, or the raw negative kernel result (`-errno`): a
/// missing capability (`PermissionDenied`), a non-settable state
/// (`OutOfRange`), or a clock that is not wired (`NotImplemented`). The
/// wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn wall_time_set(time: Time64, state: WallTimeState) -> i64 {
    let bytes = time.to_le_bytes();
    let time_ptr = bytes.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before reading.
    // `bytes` is a live local for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_WALL_TIME_SET,
            [
                time_ptr,
                bytes.len() as u64,
                u64::from(state.as_u8()),
                0,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Read the kernel's per-boot identifier ([`BootId`])
/// (`SyscallNumber::BOOT_ID_GET`; P-E).
///
/// Returns the 16-byte [`BootId`] the kernel minted for this boot — a public
/// per-boot nonce, stable within a boot and fresh across boots. Unprivileged,
/// like [`clock_get`].
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`). The notable case is
/// `EntropyNotReady`: a port whose random subsystem could not be seeded in
/// time has no boot id, and the kernel fails closed rather than return the
/// all-zero [`BootId::UNSET`] sentinel. The wrapper hides no error.
pub fn boot_id() -> Result<BootId, i64> {
    let mut buf = [0u8; BOOT_ID_LEN];
    let out_ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `buf` is a live exclusive local for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_BOOT_ID_GET, [out_ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // The kernel returns the wire length; decode it (fail closed on a
    // malformed image — never inventing an id).
    BootId::from_bytes(&buf).map_err(Errno::to_syscall)
}

/// Read the kernel's boot-static machine summary ([`BootFacts`])
/// (`SyscallNumber::BOOT_FACTS_GET`).
///
/// Returns the machine facts the kernel minted once at boot from
/// kernel-attested state: the CPU architecture, the boot CPU's discovered
/// model name, the number of processor cores brought under the scheduler,
/// and the installed physical memory the boot path discovered.
/// Unprivileged, like [`boot_id`] — the facts are the machine's public
/// shape, never live state or a secret.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`). The notable case is
/// `NotImplemented`: a boot path that never installed the facts (the kernel
/// fails closed rather than fabricate a machine shape). The wrapper hides no
/// error.
pub fn boot_facts() -> Result<BootFacts, i64> {
    let mut buf = [0u8; BootFacts::WIRE_LEN];
    let out_ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `buf` is a live exclusive local for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_BOOT_FACTS_GET, [out_ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // The kernel returns the wire length; decode it (fail closed on a
    // malformed image — never inventing a machine shape).
    BootFacts::from_bytes(&buf).map_err(Errno::to_syscall)
}

/// Read the calling task's own kernel-attested [`Origin`]
/// (`SyscallNumber::SELF_ORIGIN`).
///
/// Returns the caller's own [`Origin`] — trust domain, owning uid/gid, task
/// id, process-instance [`tairix_abi::ProcId`], and the non-secret
/// effective-capability summary. This is the self-directed twin of
/// [`call_peer_origin`]: where that lets a server learn the identity of the
/// *peer* it is servicing, this lets a task learn its *own*. Every field is
/// built by the kernel from the caller's own task record, so it cannot be
/// forged. Unprivileged, like [`boot_id`] — a task may always learn its own
/// identity.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`): the kernel writes the
/// origin into a stack buffer here, so the only failures are a malformed
/// decode (`OutOfRange` / `BufferTooSmall`, which a correct kernel never
/// produces). The wrapper hides no error.
pub fn self_origin() -> Result<Origin, i64> {
    let mut buf = [0u8; ORIGIN_WIRE_LEN];
    let out_ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `buf` is a live exclusive local for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret =
        unsafe { raw_syscall(NUM_SELF_ORIGIN, [out_ptr, buf.len() as u64, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // The kernel returns the wire length; decode it (fail closed on a
    // malformed image — never inventing an identity).
    Origin::from_bytes(&buf).map_err(Errno::to_syscall)
}

/// One elevation request, posted to the console's supervisor.
///
/// Post `request` to the elevation broker serving this console and block until
/// the exchange resolves.
///
/// It reads the caller's kernel-attested console from [`self_origin`], names
/// the per-console rendezvous, and performs the synchronous IPC call.
/// Unprivileged: the gate is the re-authentication itself (performed by the
/// broker), exactly as the login prompt is reachable by anyone at the
/// keyboard.
///
/// # Security
///
/// An [`ElevateRequest`] carries a plaintext password — every form does.
/// The encoded request therefore lives in a [`Wiped`] buffer, which erases
/// itself when the scope ends: the value returned, the `?` that returned
/// early, and an unwind all erase it alike, so no future edit can grow an
/// exit path that leaves a password on the stack. The erase is volatile, so
/// an optimiser cannot drop it as a store nobody reads.
///
/// The reply carries no secret, so it needs no such treatment.
///
/// # Errors
///
/// Returns the [`Errno`] naming the failure: no console to elevate on, an
/// encoding error, a transport failure, a protocol mismatch, or the broker's
/// own refusal (for example `PermissionDenied` on a wrong password).
///
/// # Panics
///
/// Never: `reply` is only indexed by the length the transport reported, and
/// an over-long one is refused at the decode.
pub fn elevate<'a>(
    request: &ElevateRequest<'_>,
    reply: &'a mut [u8],
) -> Result<ElevateReply<'a>, Errno> {
    let console = self_origin().map_err(Errno::from_syscall)?.console();
    let endpoint = elevate_endpoint(console)?;
    let mut buf = Wiped::<ELEVATE_MAX_REQUEST>::new();
    elevate_exchange(endpoint, request, &mut buf[..], reply)
}

/// Encode `request` into `buf`, post it to `endpoint`, and decode the reply
/// out of `reply`.
///
/// Split out from [`elevate`] so the exchange can be driven against a
/// caller-owned buffer whose contents a test can inspect once the call has
/// returned. Erasing that buffer is the caller's guard, never this function's
/// business: keeping the two apart is what lets the test prove the erase
/// happens on the failing paths too.
fn elevate_exchange<'a>(
    endpoint: u64,
    request: &ElevateRequest<'_>,
    buf: &mut [u8],
    reply: &'a mut [u8],
) -> Result<ElevateReply<'a>, Errno> {
    let len = request.encode(buf)?;
    let reply_len = ipc_call(endpoint, &buf[..len], reply).map_err(Errno::from_syscall)?;
    let answered = reply.get(..reply_len).ok_or(Errno::OutOfRange)?;
    ElevateReply::decode(answered)
}

/// Read the **unfiltered, global** kernel introspection view
/// (`SyscallNumber::SYSINFO_INTROSPECT`; P-C).
///
/// `domain` is a [`tairix_abi::IntrospectDomain`] discriminant; `arg` is the
/// domain-specific selector (a record offset for the paged domains, unused
/// otherwise); `buf` receives the encoded records and returns the byte count
/// written. For the per-task-limits domain the target task's 128-bit
/// [`tairix_abi::ProcId`] is written into `buf` on entry (a `u64` `arg` cannot
/// carry it).
///
/// Gated kernel-side on [`tairix_abi::CapabilityId::SYSINFO_INTROSPECT`],
/// held only by the `sysinfod` broker — the kernel returns the whole system's
/// state and never narrows by principal; the wrapper adds no authority. The
/// whole answer or none: an undersized buffer is refused with `BufferTooSmall`
/// rather than truncated mid-record.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`): the caller lacks the
/// capability, no introspection source is wired (`NotImplemented`), the domain
/// is unknown (`OutOfRange`), the target task does not exist (`NotFound`), or
/// `buf` is too small (`BufferTooSmall`).
pub fn sysinfo_introspect(domain: u32, arg: u64, buf: &mut [u8]) -> Result<usize, i64> {
    let len = buf.len() as u64;
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before touching it.
    // `buf` is a live exclusive `&mut [u8]` for the duration of the call, so
    // the pair denotes memory the kernel may read (the target id on entry) and
    // fill (the encoded answer).
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_SYSINFO_INTROSPECT,
            [u64::from(domain), arg, ptr, len, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // Defence in depth: clamp the kernel's count to the buffer so a buggy
    // count can never drive an out-of-bounds slice in the caller, exactly as
    // `hw_tree_read` clamps.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(buf.len()))
}

/// Read the character-cell geometry of the text console backing standard
/// stream `fd` (`SyscallNumber::TERMINAL_SIZE`; P-C — the `top` terminal UI).
///
/// `fd` is a standard descriptor the caller owns (typically
/// [`tairix_abi::STDOUT`]).
/// Unprivileged, like [`clock_get`]: a program may always ask how big its own
/// terminal is.
///
/// # Errors
///
/// Returns the raw negative kernel result (`-errno`). The notable case is
/// `NotImplemented`: the kernel reports a size only for a console whose grid
/// it actually knows (a framebuffer text console). For a byte-stream console
/// (a UART), whose remote terminal size the kernel cannot attest, the call
/// fails closed and the caller applies the conventional fallback — the kernel
/// never fabricates a size. An `fd` that is not an open stream fails
/// `NotFound`. The wrapper hides no error.
pub fn terminal_size(fd: u32) -> Result<TerminalSize, i64> {
    let mut buf = [0u8; TERMINAL_SIZE_WIRE_LEN];
    let out_ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `buf` is a live exclusive local for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_TERMINAL_SIZE,
            [u64::from(fd), out_ptr, buf.len() as u64, 0, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // The kernel returns the wire length; decode it (fail closed on a
    // malformed image — never inventing a size).
    TerminalSize::from_bytes(&buf).map_err(Errno::to_syscall)
}

/// Create a kernel-owned, zeroed, cross-process shared-memory region and map
/// it into the calling task (`SyscallNumber::SHM_CREATE`; `plans/USB.md`
/// U3a2 — the URB data-buffer primitive).
///
/// `len` is the region length in bytes; the kernel allocates a
/// physically-contiguous, zeroed region, maps it cacheable `RW`/non-exec,
/// guard-bracketed, into the caller's own address space, records the caller
/// as its owner, and mints the owner the matching per-region
/// [`HwResourceKind::Shared`](tairix_abi::hwtree::HwResourceKind) grant so it
/// may forward the region onto a node it emits. The region id is written to
/// `id_out`. The call carries `CAP_SHM` (enforced kernel-side before any
/// state is touched).
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the base virtual address of
/// the newly mapped region, and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`) — `id_out` is left untouched
/// on a negative result. The wrapper surfaces that raw signed value; it adds
/// no authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 shm_create-result encoding (base ≥ 0, else -errno).
pub fn shm_create(len: usize, id_out: &mut u64) -> i64 {
    let id_ptr = core::ptr::from_mut::<u64>(id_out) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `id_out` is a live exclusive
    // `&mut u64` for the duration of the call, so the pointer denotes writable
    // memory the kernel may fill with the new region's id; the kernel
    // validates it against the caller's own address space before writing.
    let ret = unsafe { raw_syscall(NUM_SHM_CREATE, [len as u64, id_ptr, 0, 0, 0, 0]) };
    ret as i64
}

/// Map a **granted** shared-memory region into the calling task
/// (`SyscallNumber::SHM_MAP`; `plans/USB.md` U3a2).
///
/// `handle` is an unforgeable, kernel-issued per-region grant handle the
/// kernel minted this task itself — never a raw address, and never one
/// another process delegated, which maps through [`shm_map_from`]: the kernel
/// resolves it **owner-checked against the calling task**, confirms it names
/// a shared region, maps the *same* frames cacheable
/// `RW`/non-exec, guard-bracketed, into the caller's own address space, and
/// bumps the region's reference count so neither holder frees frames the other
/// still maps. A forged or wrong-kind handle resolves to nothing and is
/// refused. On success the region's byte length — the kernel's own record,
/// never the granting task's claim, so a server sizes its view of the shared
/// bytes from the kernel's answer — is written to `len_out`. The call carries
/// `CAP_SHM` (enforced kernel-side).
///
/// The kernel encodes the result as a signed register following the standard
/// `abi-v1` convention: a non-negative value is the base virtual address of
/// the mapping, and a negative value is `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`) — `len_out` is left untouched
/// on a negative result. The wrapper surfaces that raw signed value; it adds
/// no authority and hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 shm_map-result encoding (base ≥ 0, else -errno).
pub fn shm_map(handle: u64, len_out: &mut u64) -> i64 {
    let len_ptr = core::ptr::from_mut::<u64>(len_out) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. `len_out` is a live exclusive
    // `&mut u64` for the duration of the call, so the pointer denotes
    // writable memory the kernel may fill with the mapped region's byte
    // length; the kernel validates it against the caller's own address space
    // before writing.
    let ret = unsafe { raw_syscall(NUM_SHM_MAP, [handle, len_ptr, 0, 0, 0, 0]) };
    ret as i64
}

/// [`shm_map`] for a region another process delegated this task, only if
/// `grantor` delegated it and it spans no more pages than `most` bytes
/// (`SyscallNumber::SHM_MAP_FROM`).
///
/// What a server maps a region a client named with, binding the map to the
/// client the request came from: a handle `grantor` did not delegate fails
/// closed with `-errno` (`NotFound`), like one that never existed, and a
/// region past `most` with `LengthOutOfRange`, unmapped.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 shm_map-result encoding (base ≥ 0, else -errno).
pub fn shm_map_from(handle: u64, grantor: ProcId, most: usize, len_out: &mut u64) -> i64 {
    let instance = grantor.to_le_bytes();
    let len_ptr = core::ptr::from_mut::<u64>(len_out) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke. `instance` is this
    // frame's array, live across the call and exactly the length passed;
    // `len_out` is a live exclusive `&mut u64` the kernel validates against
    // the caller's own address space before writing.
    let ret = unsafe {
        raw_syscall(
            NUM_SHM_MAP_FROM,
            [
                handle,
                instance.as_ptr() as u64,
                instance.len() as u64,
                most as u64,
                len_ptr,
                0,
            ],
        )
    };
    ret as i64
}

/// Map this task's spawn share — the one region a drawing-sandbox spawn handed
/// it (`SyscallNumber::SHARE_MAP`) — writing its byte length to `len_out`.
///
/// Returns the base address, or `-errno`: `NotFound` for a task handed none,
/// `AlreadyExists` once it is mapped.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 map-result encoding (base ≥ 0, else -errno).
pub fn share_map(len_out: &mut u64) -> i64 {
    let len_ptr = core::ptr::from_mut::<u64>(len_out) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke. `len_out` is a live
    // exclusive `&mut u64` the kernel validates against the caller's own
    // address space before writing.
    let ret = unsafe { raw_syscall(NUM_SHARE_MAP, [len_ptr, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Release the calling task's mapping of a shared-memory region
/// (`SyscallNumber::SHM_UNMAP`; `plans/USB.md` U3a2).
///
/// `base` is the mapping a prior [`shm_create`], [`shm_create_dma`],
/// [`shm_map`] or [`shm_map_from`] returned, released whole; the kernel
/// resolves it against the caller's own mappings, unmaps it, and drops the
/// caller's reference to the region — the region's frames are scrubbed and
/// freed only when the last reference is dropped. Returns `0` on success, or
/// the raw negative kernel result (`-errno`). The wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn shm_unmap(base: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel resolves
    // `base` against the caller's own mappings before unmapping anything. No
    // user pointer is dereferenced.
    let ret = unsafe { raw_syscall(NUM_SHM_UNMAP, [base, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Grant the serving task of call endpoint `endpoint` the shared-memory region
/// `region` the caller holds, on `terms` (`SyscallNumber::SHM_GRANT`,
/// `plans/DISPLAY.md` D7a — the display client hands its frame buffer to the
/// display service), returning the minted grant handle (≥ 1) or `-errno`.
///
/// The kernel requires `CAP_SHM`, confirms the caller itself holds a `Shared`
/// grant of `region` that passes `terms` on (delegation never widens
/// authority), resolves the **live serving task** of `endpoint` at grant time —
/// never a caller-supplied (recyclable) PID — and mints that task its own
/// unforgeable handle for the region; the mint is audited. The caller
/// forwards the returned handle in-band (an IPC request field); it resolves
/// only when presented by the recipient task's own [`shm_map_from`] naming
/// the caller, so the number is useless to a bystander. An unknown region, a region the caller
/// cannot map, or an unknown endpoint fails closed with `-errno`
/// (`NotFound`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 handle-or-errno encoding (handle ≥ 1, else -errno).
pub fn shm_grant(region: u64, endpoint: u64, terms: ShareTerms) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel validates `CAP_SHM`, the caller's own region
    // grant, and the endpoint before minting anything.
    let ret = unsafe {
        raw_syscall(
            NUM_SHM_GRANT,
            [region, endpoint, terms.as_u32().into(), 0, 0, 0],
        )
    };
    ret as i64
}

/// Grant the serving task of call endpoint `recipient` the right to *call*
/// call endpoint `endpoint`, which the caller already holds
/// (`SyscallNumber::CALL_GRANT`, `plans/FIX-IO.md` `IO6b` — the endpoint
/// sibling of [`shm_grant`], so a composing service can drive the several
/// member devices an array is made of), returning the minted grant handle
/// (≥ 1) or `-errno`.
///
/// The kernel requires `CAP_IPC_ENDPOINT`, confirms the caller itself holds
/// an `Endpoint` grant covering `endpoint` **before** reading any endpoint
/// state (delegation never widens authority), resolves the **live serving
/// task** of `recipient` at grant time — never a caller-supplied
/// (recyclable) PID — and mints that task its own unforgeable handle; the
/// mint is audited. The caller forwards the returned handle in-band (an IPC
/// request field). A grant the caller does not hold and an unknown
/// recipient endpoint both fail closed with `-errno` (`NotFound`), so the
/// reply confirms nothing about foreign endpoints.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 handle-or-errno encoding (handle ≥ 1, else -errno).
pub fn call_grant(endpoint: u64, recipient: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel validates `CAP_IPC_ENDPOINT`, the caller's own
    // endpoint grant, and the recipient endpoint before minting anything.
    let ret = unsafe { raw_syscall(NUM_CALL_GRANT, [endpoint, recipient, 0, 0, 0, 0]) };
    ret as i64
}

/// Delegate the caller's own descriptor `fd` — a filesystem file, a pipe
/// end or a directory — to the process instance `recipient` as a one-shot
/// grant, a file's bounded above by `write_ceiling` bytes, returning the
/// minted handle (≥ 1)
/// or `-errno` (`SyscallNumber::FD_GRANT`, `plans/CAPABILITY_USE.md` CU6 —
/// the file picker's user-mediated hand-off; `plans/APPDATA.md` §3.8 — the
/// app-data service's blob descriptor).
///
/// Requires `CAP_FS_ACCESS`, a pipe end's hand-off included; the mint is
/// audited. `recipient` is the
/// attested `ProcId` the grantor read from an `Origin` (`call_peer_origin`,
/// `self_origin`, `child_origin`) — never a task id, which is redrawn once its
/// task is gone and so may name a later holder by the time the grant is
/// minted. An instance no live process holds fails closed (`NotFound`), and the
/// instance is recorded with the delegation so only that process can redeem
/// it. The kernel captures the *caller's* identity and effective capability
/// set with a file's path, so every operation on the redeemed descriptor is
/// re-authorised under the grantor's authority. A pipe end is handed on as
/// itself: until it is redeemed or let go it holds its side open, as a
/// descriptor would.
///
/// The delegation carries the descriptor's **own** read/write access and no
/// more, so it never widens what the grantor opened. `write_ceiling` is the
/// highest file length the recipient may write or truncate to: zero for a
/// read-only file and for a pipe end, which has no extent, and for a writable
/// file a stated bound or [`tairix_abi::GRANT_EXTENT_INHERIT`], this task's
/// own reach, which a delegation it was itself handed can only narrow; zero
/// is refused for a writable file. `flags` is
/// [`tairix_abi::GRANT_FILE_ONLY`] to delegate only a regular file,
/// [`tairix_abi::GRANT_SUBTREE`] to delegate a directory as a capability to
/// what lies beneath it — read-only under a zero ceiling, else writable with
/// each file bounded by the ceiling — or zero. A pty end, a resource, a
/// directory without `GRANT_SUBTREE`, anything but a regular file under
/// `GRANT_FILE_ONLY` or a directory under `GRANT_SUBTREE`, and a flag not
/// defined fail closed with `-errno` (`OutOfRange`), and a fresh delegation
/// past the caller's pending bound to `recipient`, or a pipe end past those
/// it may have in flight, with `LimitExceeded`.
///
/// The caller forwards the returned handle in-band (e.g. a window-channel
/// event field, or an app-data reply); it resolves only when presented by
/// the recipient's own [`fd_redeem`], so the number is useless to a
/// bystander. [`File::from_delegation`] is the owned redemption.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 handle-or-errno encoding (handle ≥ 1, else -errno).
pub fn fd_grant(fd: u32, write_ceiling: u64, recipient: ProcId, flags: u64) -> i64 {
    let instance = recipient.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // this frame's `instance` array, live across the call and exactly the
    // length passed; the kernel validates `CAP_FS_ACCESS`, the caller's own
    // descriptor, the ceiling against that descriptor's access, and that the
    // instance names a live process before minting anything.
    let ret = unsafe {
        raw_syscall(
            NUM_FD_GRANT,
            [
                u64::from(fd),
                write_ceiling,
                instance.as_ptr() as u64,
                instance.len() as u64,
                flags,
                0,
            ],
        )
    };
    ret as i64
}

/// Redeem an [`fd_grant`] handle minted to the calling task, installing
/// the delegated file or pipe end into the caller's own open table and
/// returning the fresh descriptor number (≥ 0) or `-errno`
/// (`SyscallNumber::FD_REDEEM`).
///
/// Unprivileged: receiving user-mediated, already-checked authority is the
/// point of the delegation — every later read of a delegated file is still
/// VFS-checked under the grantor's captured identity. One-shot: the grant is consumed only
/// when the descriptor allocation succeeds, so a refused redemption leaves
/// it intact and a redeemed handle can never be redeemed twice. A handle
/// minted to another task fails closed with `-errno` (`NotFound`),
/// indistinguishable from one that never existed.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 fd-or-errno encoding (fd ≥ 0, else -errno).
pub fn fd_redeem(handle: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel resolves the handle owner-bound before
    // installing anything.
    let ret = unsafe { raw_syscall(NUM_FD_REDEEM, [handle, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// A second descriptor of this process's on the open file description its
/// descriptor `fd` is one handle on — whatever it holds, with the same access,
/// cursor and lock owner — returning its number (≥ 0) or `-errno`
/// (`SyscallNumber::FD_DUP`).
///
/// Unprivileged: the copy confers nothing `fd` does not. A descriptor this
/// process does not hold, a console-backed standard stream among them, fails
/// closed with `-errno` (`NotFound`); a copy past its `open-files` bound with
/// `LimitExceeded`, past the descriptor numbers with `OutOfRange`, and with no
/// room for it with `OutOfMemory`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 fd-or-errno encoding (fd ≥ 0, else -errno).
pub fn fd_dup(fd: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel resolves `fd` in the caller's own table.
    let ret = unsafe { raw_syscall(NUM_FD_DUP, [u64::from(fd), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// [`fd_redeem`], only if `grantor` minted the delegation
/// (`SyscallNumber::FD_REDEEM_FROM`).
///
/// What a service redeeming a handle another process named to it calls, so
/// it cannot be made to consume a delegation somebody else minted to it. A
/// handle `grantor` did not mint fails closed with `-errno` (`NotFound`),
/// like one that never existed, and stays pending for its own grantor.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 fd-or-errno encoding (fd ≥ 0, else -errno).
pub fn fd_redeem_from(handle: u64, grantor: ProcId) -> i64 {
    let instance = grantor.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // this frame's `instance` array, live across the call and exactly the
    // length passed; the kernel resolves the handle owner-bound and
    // grantor-bound before installing anything.
    let ret = unsafe {
        raw_syscall(
            NUM_FD_REDEEM_FROM,
            [
                handle,
                instance.as_ptr() as u64,
                instance.len() as u64,
                0,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Tell `recipient`, one-shot, where the caller's own descriptor `fd` points,
/// answering the handle it redeems through [`fd_redeem_location`]
/// (`SyscallNumber::FD_GRANT_LOCATION`).
///
/// Confers nothing: the recipient can open nothing through it, and is told
/// the path only when it may name paths itself, as the user `fd` reaches its
/// file as. So a program holding no filesystem capability may call it.
///
/// # Errors
///
/// [`Errno::NotFound`] for a descriptor not held or a recipient that is no
/// live process, [`Errno::OutOfRange`] for a pipe, pty or resource, and
/// [`Errno::LimitExceeded`] with too many pending to that recipient.
pub fn fd_grant_location(fd: u32, recipient: ProcId) -> Result<u64, Errno> {
    let instance = recipient.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // this frame's `instance` array, live across the call and exactly the
    // length passed; the kernel resolves the caller's own descriptor and the
    // live recipient before minting anything.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the handle-or-errno encoding (handle ≥ 1, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_FD_GRANT_LOCATION,
            [
                u64::from(fd),
                instance.as_ptr() as u64,
                instance.len() as u64,
                0,
                0,
                0,
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    #[allow(clippy::cast_sign_loss)] // `ret >= 0` here: it is the handle.
    Ok(ret as u64)
}

/// Write the absolute path the [`fd_grant_location`] handle `handle`, minted
/// to the caller by `grantor`, tells into `out`, answering its length
/// (`SyscallNumber::FD_REDEEM_LOCATION`).
///
/// # Errors
///
/// [`Errno::NotFound`] for a handle `grantor` did not mint to the caller,
/// [`Errno::OutOfRange`] for a file delegation, and
/// [`Errno::BufferTooSmall`] for `out` shorter than the path, each leaving it
/// pending; [`Errno::PermissionDenied`] when the descriptor reaches its file
/// as another user, or without `CAP_FS_ACCESS`.
pub fn fd_redeem_location(handle: u64, grantor: ProcId, out: &mut [u8]) -> Result<usize, Errno> {
    let instance = grantor.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. Both pointers are to
    // live buffers exactly the lengths passed — `instance` in this frame and
    // the caller's `out`, which the kernel writes at most `out.len()` bytes
    // of — and the kernel resolves the handle owner- and grantor-bound first.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the length-or-errno encoding (length ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_FD_REDEEM_LOCATION,
            [
                handle,
                instance.as_ptr() as u64,
                instance.len() as u64,
                out.as_mut_ptr() as u64,
                out.len() as u64,
                0,
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    usize::try_from(ret)
        .ok()
        .filter(|&len| len <= out.len())
        .ok_or(Errno::LengthOutOfRange)
}

/// Ask what seat `seat` is to the in-flight caller of served call endpoint
/// `endpoint` (ticket `ticket`) (`SyscallNumber::CALL_PEER_SEAT`,
/// `plans/DISPLAY.md` D7a — the display service's per-present check): the
/// generation of the live lease it holds, or `None` where it holds none and the
/// seat is given to it, so is its to take.
///
/// Valid only between [`call_recv`] and [`call_reply`] on an endpoint the
/// caller owns and may receive from (the [`call_peer_origin`] window): a
/// server learns seat facts only about a task it is actively servicing, so
/// seat ownership is never enumerable through this path. The kernel reads
/// the seat's **live** lease at check time — a revocation between two
/// frames refuses the very next present.
///
/// # Errors
///
/// [`Errno::SeatNotOwner`] for a peer that neither holds the seat nor is given
/// it, [`Errno::SeatRevoked`] for one yet to acknowledge its eviction,
/// [`Errno::NotFound`] for no such seat, endpoint, or in-service ticket, and
/// [`Errno::PermissionDenied`] when the caller does not own the endpoint or
/// lacks its receive capability.
pub fn call_peer_seat(
    endpoint: u64,
    ticket: u64,
    seat: u64,
) -> Result<Option<core::num::NonZeroU64>, Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel gates it on endpoint ownership + receive
    // capability before reading any seat state.
    let ret = unsafe { raw_syscall(NUM_CALL_PEER_SEAT, [endpoint, ticket, seat, 0, 0, 0]) };
    Errno::syscall_result(ret.cast_signed()).map(core::num::NonZeroU64::new)
}

/// Ask whether the in-flight caller of served call endpoint `endpoint`
/// (ticket `ticket`) owns port `port` (`SyscallNumber::CALL_PEER_PORT`), so a
/// server posts only into a port its caller can drain.
///
/// Valid in the [`call_peer_origin`] window, on an endpoint the caller owns
/// and may receive from.
///
/// # Errors
///
/// [`Errno::PermissionDenied`] when the peer does not own the port — an
/// unbound port answers the same — or the caller is not the endpoint's
/// server, and [`Errno::NotFound`] for an unknown endpoint or ticket or an
/// ended peer.
pub fn call_peer_port(endpoint: u64, ticket: u64, port: u64) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel gates it on endpoint ownership before reading
    // any port.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret = unsafe { raw_syscall(NUM_CALL_PEER_PORT, [endpoint, ticket, port, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// Carve a shared region a DMA master driving `reach` address bits may reach
/// with `access` under the caller's `Dma` grant `handle`, which the processes that
/// map it cache as `caching` says (`SyscallNumber::SHM_CREATE_DMA`).
///
/// Returns the base virtual address of the caller's mapping, or `-errno`. On
/// success `out` holds the region id and the region's device address —
/// translated through the grant's bus window. The kernel demands `CAP_MEM_DMA`,
/// `CAP_SHM`, and a caller loaded for a node, whose quarantine the region
/// binds, and refuses a read-only region to a device no unit translates.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 base-or-errno encoding (base ≥ 0, else -errno).
pub fn shm_create_dma(
    handle: u64,
    len: usize,
    reach: DmaReach,
    (access, caching): (DmaAccess, DmaCaching),
    out: &mut [u64; 2],
) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the kernel validates
    // the call on the far side of the trap. The output is a live exclusive
    // reference for the call's duration, exactly the bytes the kernel writes,
    // which it validates against the caller's own address space before writing.
    let ret = unsafe {
        raw_syscall(
            NUM_SHM_CREATE_DMA,
            [
                handle,
                len as u64,
                u64::from(reach.bits()),
                u64::from(access.as_u32()),
                u64::from(caching.as_u32()),
                out.as_mut_ptr() as u64,
            ],
        )
    };
    ret as i64
}

/// Map the shared region `region` names, which `grantor` delegated the caller
/// and which spans `len` bytes, into context `context` of the caller's device,
/// driving `reach` address bits, for it to use with `access`
/// (`SyscallNumber::DMA_REGION_MAP`).
///
/// Returns the address the device reaches its first byte at, or `-errno`. The
/// kernel demands `CAP_MEM_DMA`, `CAP_SHM` and a device a unit translates; it
/// maps the region into none of the caller's own memory.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 address-or-errno encoding (address ≥ 1, else -errno).
pub fn dma_region_map(
    context: u64,
    region: u64,
    grantor: ProcId,
    len: usize,
    reach: DmaReach,
    access: DmaAccess,
) -> i64 {
    let instance = grantor.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // this frame's `instance` array, live across the call and of the length
    // the kernel reads; it resolves both handles against the caller.
    let ret = unsafe {
        raw_syscall(
            NUM_DMA_REGION_MAP,
            [
                context,
                region,
                instance.as_ptr() as u64,
                len as u64,
                u64::from(reach.bits()),
                u64::from(access.as_u32()),
            ],
        )
    };
    ret as i64
}

/// Take the region [`dma_region_map`] mapped at `device_addr` in context
/// `context` away from the caller's device
/// (`SyscallNumber::DMA_REGION_UNMAP`). Returns `0`, or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // `0` or `-errno`, which fits an i64.
pub fn dma_region_unmap(context: u64, device_addr: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the arguments are a
    // handle and an address the kernel only looks up.
    let ret = unsafe { raw_syscall(NUM_DMA_REGION_UNMAP, [context, device_addr, 0, 0, 0, 0]) };
    ret as i64
}

/// Settle the start of the `len` bytes from `offset` of the shared region the
/// caller maps at `base` between the CPUs' caches and the devices it is mapped
/// into that snoop none (`SyscallNumber::SHM_SYNC`): how many bytes it did, at
/// least one of any, or `-errno`. [`shm::SharedRegion::sync`] does them all.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-or-errno encoding.
pub fn shm_sync(base: u64, offset: u64, len: usize) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel looks `base`
    // up among the caller's own mappings and changes no byte of it.
    let ret = unsafe { raw_syscall(NUM_SHM_SYNC, [base, offset, len as u64, 0, 0, 0]) };
    ret as i64
}

/// Whether shared region `region`, which the caller carved for its device,
/// still holds its memory (`SyscallNumber::SHM_LIVES`): something maps it or
/// some device reaches it, whether or not the caller does.
#[must_use]
pub fn shm_lives(region: u64) -> bool {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel looks
    // `region` up among those the caller carved and changes nothing.
    let ret = unsafe { raw_syscall(NUM_SHM_LIVES, [region, 0, 0, 0, 0, 0]) };
    ret == 0
}

/// Grant the task whose call `ticket` on `endpoint` the caller is serving the
/// right to map shared region `region` (`SyscallNumber::SHM_GRANT_PEER`),
/// returning the minted handle (≥ 1) or `-errno`.
///
/// The reply-side counterpart of [`shm_grant`]: the caller forwards the handle
/// in its reply, and it resolves only for the recipient's [`shm_map_from`]
/// naming the caller. The
/// kernel demands `CAP_SHM`, the caller's own grant for the region, and that
/// the caller serves `endpoint`; a recipient that has ended receives nothing.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 handle-or-errno encoding (handle ≥ 1, else -errno).
pub fn shm_grant_peer(region: u64, endpoint: u64, ticket: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke — the call carries no
    // pointers, and the kernel checks the region grant and the endpoint's
    // ownership before minting anything.
    let ret = unsafe { raw_syscall(NUM_SHM_GRANT_PEER, [region, endpoint, ticket, 0, 0, 0]) };
    ret as i64
}

/// Grant the process instance `recipient` shared region `region`, on `terms`
/// (`SyscallNumber::SHM_GRANT_TO`), returning the minted handle (≥ 1)
/// or `-errno`.
///
/// The sibling of [`shm_grant`] and [`shm_grant_peer`] for a recipient that
/// binds no endpoint and has no call in service: `recipient` is the attested
/// `ProcId` read from an `Origin` ([`child_origin`], `call_peer_origin`),
/// resolved as the grant is minted, so an instance no live process holds
/// receives nothing (`NotFound`). The kernel demands `CAP_SHM` and the
/// caller's own grant for the region, passing `terms` on, and refuses a fresh
/// grant once the caller already has [`tairix_abi::SHM_GRANT_TO_MAX`] regions
/// with that recipient (`LimitExceeded`); the mint is audited. The caller
/// forwards the handle in-band; it maps only through the recipient's
/// [`shm_map_from`] naming the caller.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 handle-or-errno encoding (handle ≥ 1, else -errno).
pub fn shm_grant_to(region: u64, recipient: ProcId, terms: ShareTerms) -> i64 {
    let instance = recipient.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke. The one pointer is to
    // this frame's `instance` array, live across the call and exactly the
    // length passed; the kernel validates `CAP_SHM`, the caller's own region
    // grant, and that the instance names a live process before minting.
    let ret = unsafe {
        raw_syscall(
            NUM_SHM_GRANT_TO,
            [
                region,
                instance.as_ptr() as u64,
                instance.len() as u64,
                terms.as_u32().into(),
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Whether the task whose call `ticket` on `endpoint` the caller is serving
/// holds a grant covering `resource` (`SyscallNumber::CALL_PEER_HOLDS`), for
/// the DMA controller serving `endpoint`.
///
/// `0` when it does, else `-errno`: `PermissionDenied` when it holds none or
/// the caller does not serve `endpoint` under its controller duty,
/// `OutOfRange` for a record other than a request line naming `endpoint` or an
/// MMIO window, and `NotFound` for an unknown endpoint, a call not in service,
/// or a caller that has ended.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 zero-or-errno encoding.
pub fn call_peer_holds(
    endpoint: u64,
    ticket: u64,
    resource: &tairix_abi::hwtree::HwResource,
) -> i64 {
    let record = resource.to_le_bytes();
    let record_ptr = record.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke. `record` outlives the
    // call and holds exactly the one wire-encoded record the kernel copies
    // in; it writes nothing back.
    let ret = unsafe { raw_syscall(NUM_CALL_PEER_HOLDS, [endpoint, ticket, record_ptr, 0, 0, 0]) };
    ret as i64
}

/// Read the hardware-tree node the task whose call `ticket` on `endpoint` the
/// caller is serving was admitted for (`SyscallNumber::CALL_PEER_NODE`),
/// copying its wire record into `out` and returning its length; decode it with
/// [`tairix_abi::HwNode::from_bytes`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): `PermissionDenied` when the
/// caller does not serve `endpoint`, `BufferTooSmall` for a buffer shorter
/// than [`tairix_abi::HwNode::WIRE_LEN`], and `NotFound` for an unknown
/// endpoint, a call not in service, a caller that is no driver loaded for a
/// node, or a node that has left the tree.
pub fn call_peer_node(endpoint: u64, ticket: u64, out: &mut [u8]) -> Result<usize, i64> {
    let out_ptr = out.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before writing.
    // `out` is a live exclusive `&mut [u8]` for the duration of the call.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
    let ret = unsafe {
        raw_syscall(
            NUM_CALL_PEER_NODE,
            [endpoint, ticket, out_ptr, out.len() as u64, 0, 0],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    // A count past the buffer can never drive an out-of-bounds slice.
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    Ok((ret as usize).min(out.len()))
}

/// Create a kernel **wait-set**: a multiplexing object that observes the
/// readiness of several event sources so one task can service them all
/// without a busy-poll (`SyscallNumber::WAITSET_CREATE`; `plans/USB.md` U3a3
/// — the asynchronous host-controller event loop).
///
/// Needs no capability of its own: a wait-set only ever observes resources
/// the caller already holds, each owner-checked when it is added with
/// [`waitset_ctl`]. The kernel encodes the result as a signed register: a
/// non-negative value is the wait-set handle, and a negative value is
/// `-errno`. The wrapper surfaces that raw signed value unchanged.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 waitset_create-result encoding (handle ≥ 0, else -errno).
pub fn waitset_create() -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `waitset_create` takes
    // no arguments and dereferences no user pointer. It mints a handle.
    let ret = unsafe { raw_syscall(NUM_WAITSET_CREATE, [0, 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Close a wait-set this process created (`SyscallNumber::WAITSET_CLOSE`),
/// releasing its members and returning what the set and its members were
/// charged against the `wait-sets` and `wait-set-members` limits.
///
/// # Errors
///
/// [`Errno::NotFound`] for a handle naming no set of this process.
pub fn waitset_close(set: u64) -> Result<(), Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the handle is a plain
    // scalar the kernel re-checks against the caller.
    #[allow(clippy::cast_possible_wrap)]
    // The kernel guarantees the status encoding (0, else -errno).
    let ret = unsafe { raw_syscall(NUM_WAITSET_CLOSE, [set, 0, 0, 0, 0, 0]) } as i64;
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    Ok(())
}

/// A wait-set this process created, closed when dropped.
#[derive(Debug)]
pub struct WaitSet(u64);

impl WaitSet {
    /// Create an empty wait-set.
    ///
    /// # Errors
    ///
    /// The kernel's refusal — [`Errno::LimitExceeded`] past the `wait-sets`
    /// limit.
    pub fn create() -> Result<Self, Errno> {
        Errno::syscall_result(waitset_create()).map(Self)
    }

    /// The set's handle, which [`waitset_wait`] names.
    #[must_use]
    pub const fn handle(&self) -> u64 {
        self.0
    }

    /// Add a member observing `id` of `kind`, reported as `token`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: a resource the caller does not hold, a duplicate,
    /// or [`Errno::LimitExceeded`] past the `wait-set-members` limit.
    pub fn add(&self, kind: WaitSourceKind, id: u64, token: u64) -> Result<(), Errno> {
        match waitset_ctl(self.0, WaitSetOp::Add, kind, id, token) {
            0 => Ok(()),
            refused => Err(Errno::from_syscall(refused)),
        }
    }

    /// Remove the member observing `id` of `kind`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal: [`Errno::NotFound`] for no such member.
    pub fn remove(&self, kind: WaitSourceKind, id: u64) -> Result<(), Errno> {
        match waitset_ctl(self.0, WaitSetOp::Del, kind, id, 0) {
            0 => Ok(()),
            refused => Err(Errno::from_syscall(refused)),
        }
    }

    /// Park until a member is ready or the monotonic clock reaches
    /// `deadline_ns` ([`u64::MAX`] for never), answering the ready member's
    /// token, or [`None`] once the deadline is due.
    ///
    /// # Errors
    ///
    /// The wait itself failing.
    pub fn wait_until(&self, deadline_ns: u64) -> Result<Option<u64>, Errno> {
        let timeout_ns = if deadline_ns == u64::MAX {
            tairix_abi::NO_TIMEOUT_NS
        } else {
            let now = clock_get();
            if now >= deadline_ns {
                return Ok(None);
            }
            deadline_ns - now
        };
        waitset_wait(self.0, timeout_ns)
    }
}

impl Drop for WaitSet {
    fn drop(&mut self) {
        let _ = waitset_close(self.0);
    }
}

/// Add or remove a member of a wait-set (`SyscallNumber::WAITSET_CTL`;
/// `plans/USB.md` U3a3).
///
/// `set` is the handle [`waitset_create`] minted. `op` is [`WaitSetOp::Add`]
/// or [`WaitSetOp::Del`]; `kind` selects whether `id` names an IPC call
/// endpoint the caller serves ([`WaitSourceKind::Endpoint`]), an
/// [`IrqHandle`](tairix_abi::IrqHandle) the caller bound
/// ([`WaitSourceKind::Irq`]), a child of the caller awaiting reap — a
/// PID or [`tairix_abi::waitset::WAITSET_CHILD_ANY`]
/// ([`WaitSourceKind::Child`]), a seat whose live lease the caller holds
/// via `display_acquire` ([`WaitSourceKind::SeatInput`], ready on queued
/// keyboard/pointer input *and* on losing the lease, so a revocation is
/// observed rather than parked through), a message port the caller bound
/// via [`port_bind`] ([`WaitSourceKind::Port`], ready on a delivered
/// message awaiting [`ipc_recv`]), room in a port the caller may *send* to
/// ([`WaitSourceKind::PortRoom`], ready when an [`ipc_send`] of the port's
/// largest message would not be refused for want of room or of the caller's
/// budget, so a sender holding a message the receiver must not lose parks
/// instead of dropping it), or a pipe read end of the
/// caller's own open table ([`WaitSourceKind::Stream`] — the descriptor
/// from [`pipe_create`], ready on buffered bytes or end-of-stream, drained
/// by [`fs_read`]); `token` is the caller's opaque
/// value reported by [`waitset_wait`] when this member is ready. On `Add`
/// the kernel resolves and **owner-checks** the named resource against the
/// calling task before recording it — for [`WaitSourceKind::PortRoom`] the
/// *send*-authority check `ipc_send` applies, its caller being the sender
/// rather than the binder — so the set can never observe authority the
/// caller lacks.
///
/// Returns `0` on success, or the raw negative kernel result (`-errno`): an
/// unowned/unknown resource or wrong `(kind, id)` (`NotFound`), a duplicate
/// member (`AlreadyExists`), or an unknown `op`/`kind` (`OutOfRange`). The
/// wrapper hides no error.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn waitset_ctl(set: u64, op: WaitSetOp, kind: WaitSourceKind, id: u64, token: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `waitset_ctl` dereferences
    // no user pointer — it resolves `id` against the caller's own resources and
    // records the membership change.
    let ret = unsafe {
        raw_syscall(
            NUM_WAITSET_CTL,
            [
                set,
                u64::from(op.as_u32()),
                u64::from(kind.as_u32()),
                id,
                token,
                0,
            ],
        )
    };
    ret as i64
}

/// Block until a member of a wait-set is ready (`SyscallNumber::WAITSET_WAIT`;
/// `plans/USB.md` U3a3), answering that member's token, or [`None`] once
/// `timeout_ns` passes ([`NO_TIMEOUT_NS`](tairix_abi::NO_TIMEOUT_NS) for never).
///
/// `set` is the handle [`waitset_create`] minted. The kernel parks the caller
/// off the run queue and re-arms each IRQ member's line. An IRQ member's fired
/// edge is consumed exactly like [`irq_wait`]; an endpoint member's readiness is
/// a non-consuming peek drained by [`call_recv`].
///
/// # Errors
///
/// The kernel's refusal: [`Errno::NotFound`] for a forged set handle or a
/// revoked IRQ member, [`Errno::DeviceFault`] for a quarantined one,
/// [`Errno::Silenced`] while one's device is silenced, which [`irq_wait`] on
/// that member reports and clears,
/// [`Errno::OutOfMemory`] when the wait's buffers are not on hand (another
/// thread's wait on the set holds them) and the heap cannot supply more, and
/// [`Errno::NotImplemented`] for a result the kernel never gives.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn waitset_wait(set: u64, timeout_ns: u64) -> Result<Option<u64>, Errno> {
    let mut token = 0u64;
    let token_ptr = core::ptr::from_mut::<u64>(&mut token) as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; `token` is a live local
    // for the duration of the call, so the pointer denotes writable memory the
    // kernel may fill with the ready member's token; the kernel validates it
    // against the caller's own address space before writing.
    let ret = unsafe { raw_syscall(NUM_WAITSET_WAIT, [set, timeout_ns, token_ptr, 0, 0, 0]) };
    match ret as i64 {
        0 => Ok(Some(token)),
        refused => match Errno::from_syscall(refused) {
            Errno::TimedOut => Ok(None),
            other => Err(other),
        },
    }
}

/// Park the calling task off the run queue for the life of the process.
///
/// The park a program with no further work runs: it waits, with no timeout,
/// on a futex word nothing wakes, so the task consumes no CPU, and the wait
/// needs no kernel object and no memory — it parks on a machine too short of
/// memory to make a wait-set. A spurious return parks again. A
/// `loop { yield_now() }` stand-in is the cooperative busy-poll the charter
/// forbids.
///
/// Returns only on failure, with the raw negative kernel result (`-errno`) —
/// the caller exits fail-loud with its reason rather than falling back to a
/// spin.
#[must_use = "park_forever returning means the park failed; the caller must exit fail-loud"]
pub fn park_forever() -> i64 {
    let word = AtomicU32::new(0);
    loop {
        let ret = futex_wait(&word, 0, tairix_abi::NO_TIMEOUT_NS);
        if ret < 0 {
            return ret;
        }
    }
}

/// Recover a usable byte count from a raw `abi-v1` count-result register,
/// clamping to `cap` as defence in depth.
///
/// The kernel encodes a filesystem count result as the standard signed
/// register (count ≥ 0, else `-errno`). A negative value is surfaced as the
/// raw `Err(-errno)`; a non-negative value is clamped to `cap` so a buggy or
/// hostile kernel count can never drive an out-of-bounds slice in the caller
/// (the same posture the [`io`] stream primitives and [`users_db_read`] take).
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 count-result encoding (count ≥ 0, else -errno).
#[allow(clippy::cast_possible_truncation)]
#[allow(clippy::cast_sign_loss)]
fn count_result(ret: u64, cap: usize) -> Result<usize, i64> {
    let ret = ret as i64;
    if ret < 0 {
        return Err(ret);
    }
    Ok((ret as usize).min(cap))
}

/// Open the file or directory at `path` with `flags`
/// (`SyscallNumber::FS_OPEN`), a relative `path` resolved from the working
/// directory, returning the new descriptor number.
///
/// The kernel resolves and authorises `path` through its secured VFS under
/// the caller's kernel-attested identity, applying the
/// create/exclusive/truncate/directory semantics [`OpenFlags`] encodes and
/// every per-inode owner/mode/ACL/capability and mount-flag check; the entry
/// itself is gated on [`tairix_abi::CapabilityId::FS_ACCESS`]. A refused open
/// never produces a descriptor. This is the descriptor-producing primitive
/// the higher-level [`File`] / [`Dir`] wrappers build on; a program names a
/// descriptor, never a device.
///
/// A file [`OpenFlags::CREATE`] makes is born with `mode` less the process's
/// [`umask`]; an existing one keeps its own. `mode` must fit
/// [`tairix_abi::FS_MODE_MASK`], and be `0` when `flags` do not create.
///
/// Returns the descriptor (≥ 0) or `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`), the standard `abi-v1`
/// signed-result convention; the wrapper hides no error.
#[must_use]
pub fn fs_open(path: &[u8], flags: OpenFlags, mode: u32) -> i64 {
    fs_open_at(FD_CWD, path, flags, mode)
}

/// [`fs_open`] with a relative `path` resolved from the directory `dirfd`
/// holds, or from the working directory for [`FD_CWD`].
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 fd-result encoding (fd ≥ 0, else -errno).
fn fs_open_at(dirfd: u32, path: &[u8], flags: OpenFlags, mode: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the path's `(address, len)` pair against the caller's address space
    // before reading it, and `path` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_OPEN,
            [
                u64::from(dirfd),
                address(path),
                path.len() as u64,
                u64::from(flags.bits()),
                u64::from(mode),
                0,
            ],
        )
    };
    ret as i64
}

/// The register a byte operand travels in: its address, which a slice never
/// has null, so an empty operand is a well-formed one the kernel reads no
/// byte of.
fn address(bytes: &[u8]) -> u64 {
    bytes.as_ptr() as usize as u64
}

/// The register the path of a call that may name its descriptor's own node
/// travels in: null for the empty path of [`AtFlags::EMPTY_PATH`], which
/// names no memory, else the path's address.
fn path_or_null(path: &[u8], flags: AtFlags) -> u64 {
    if path.is_empty() && flags.contains(AtFlags::EMPTY_PATH) {
        0
    } else {
        address(path)
    }
}

/// The `PathAt` record naming `path` from `dirfd`, or `None` for a path
/// longer than the record's length field holds, which the kernel's own bound
/// refuses anyway.
fn path_at(dirfd: u32, path: &[u8]) -> Option<[u8; PathAt::WIRE_LEN]> {
    let len = u32::try_from(path.len()).ok()?;
    Some(
        PathAt {
            dirfd,
            len,
            path: address(path),
        }
        .to_le_bytes(),
    )
}

/// A `(0, else -errno)` syscall result as a [`Result`], the refusal kept as
/// the raw `-errno`.
fn errno_result(ret: i64) -> Result<(), i64> {
    if ret < 0 {
        Err(ret)
    } else {
        Ok(())
    }
}

/// Resolve the resource reference `reference` (e.g. `b"sys:random"`) and open
/// it to a new descriptor with `flags` (`SyscallNumber::RESOURCE_OPEN`),
/// returning the new descriptor number.
///
/// A resource reference names a typed non-filesystem resource
/// (`plans/ALIAS.md`) — there is no `/dev`, `/proc`, or `/sys` — so this is
/// the resource analogue of [`fs_open`]: the kernel parses the reference with
/// the shared reference parser and resolves it through its capability-checked
/// namespace resolver under the caller's kernel-attested identity
/// (authorisation is per namespace, so an unprivileged resource such as
/// `sys:random` needs no capability). The descriptor it returns is read and
/// written with [`fs_read`] / [`fs_write`] and released with [`fs_close`],
/// exactly as a file handle is, but its backing is the resolved resource
/// rather than a path — so the higher-level [`File`] wrapper drives it too. A
/// malformed, unknown, or unauthorised reference never produces a descriptor.
///
/// Returns the descriptor (≥ 0) or `-errno` (recover the
/// [`tairix_abi::Errno`] discriminant as `-ret`).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 fd-result encoding (fd ≥ 0, else -errno).
pub fn resource_open(reference: &[u8], flags: OpenFlags) -> i64 {
    let ptr = reference.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before reading it.
    // `reference` is a live shared `&[u8]` for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_RESOURCE_OPEN,
            [
                ptr,
                reference.len() as u64,
                u64::from(flags.bits()),
                0,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Release the caller's open descriptor `fd` (`SyscallNumber::FS_CLOSE`).
///
/// Idempotent from the program's side only in that closing a number the
/// caller does not hold fails closed with `NotFound`; a descriptor resolves
/// only for the task that opened it. Returns `0` on success or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn fs_close(fd: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `fs_close` takes no
    // memory operand, only the descriptor number the kernel resolves against
    // the caller's own table.
    let ret = unsafe { raw_syscall(NUM_FS_CLOSE, [u64::from(fd), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Read up to `buf.len()` bytes from the open descriptor `fd` at byte
/// `offset` into `buf` (`SyscallNumber::FS_READ`), returning the number read
/// (`0` at end of file).
///
/// A single syscall transfers at most [`tairix_abi::FS_IO_MAX`] bytes; a
/// larger `buf` is split across successive calls by [`File::read_at`]. The
/// kernel resolves `fd` against the caller's own descriptor table (a forged
/// or foreign number fails closed), enforces the handle was opened for
/// reading, and validates the `(buf, len)` pair against the caller's address
/// space before writing it.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the descriptor is not the
/// caller's, was not opened for reading, the buffer faults, or no filesystem
/// is mounted (`NotImplemented`).
pub fn fs_read(fd: u32, offset: u64, buf: &mut [u8]) -> Result<usize, i64> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before writing it.
    // `buf` is a live exclusive `&mut [u8]` for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_READ,
            [u64::from(fd), offset, ptr, buf.len() as u64, 0, 0],
        )
    };
    count_result(ret, buf.len())
}

/// Write `data` to the open descriptor `fd` at byte `offset`
/// (`SyscallNumber::FS_WRITE`), returning the number of bytes written.
///
/// If the handle was opened with [`OpenFlags::APPEND`] the kernel ignores
/// `offset` and appends at the current end of file. A single syscall
/// transfers at most [`tairix_abi::FS_IO_MAX`] bytes; a larger `data` is split
/// across successive calls by [`File::write_at`]. The kernel resolves `fd`
/// against the caller's own table, enforces the handle was opened for
/// writing, honours the mount's `ro` flag, and validates the `(buf, len)`
/// pair before reading it.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the descriptor is not the
/// caller's, was not opened for writing, the mount is read-only, the buffer
/// faults, or no filesystem is mounted (`NotImplemented`).
pub fn fs_write(fd: u32, offset: u64, data: &[u8]) -> Result<usize, i64> {
    let ptr = data.as_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(ptr, len)` pair against the caller's address space before reading it.
    // `data` is a live shared `&[u8]` for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_WRITE,
            [u64::from(fd), offset, ptr, data.len() as u64, 0, 0],
        )
    };
    count_result(ret, data.len())
}

/// Read from `fd` at byte `offset` until `into` is full or the file ends,
/// answering how many bytes landed: [`File::read_at`] for a descriptor held as
/// a number rather than a [`File`], over the same one short-read loop.
///
/// # Errors
///
/// The kernel's refusal.
pub fn fs_read_full(fd: u32, offset: u64, into: &mut [u8]) -> Result<usize, Errno> {
    io::Read::read_fill(&mut PositionalIo::new(fd, offset), into).map_err(io::Error::as_errno)
}

/// Write all of `data` to `fd` from byte `offset` on: [`File::write_at`] for a
/// descriptor held as a number, over the same one short-write loop.
///
/// # Errors
///
/// The kernel's refusal; a write that stops accepting bytes is
/// [`Errno::DeviceFault`], as [`io::Error::as_errno`] reports it.
pub fn fs_write_all(fd: u32, offset: u64, data: &[u8]) -> Result<(), Errno> {
    io::Write::write_all(&mut PositionalIo::new(fd, offset), data).map_err(io::Error::as_errno)
}

/// Read the next batch of the open directory descriptor `fd`'s entries
/// into `buf` (`SyscallNumber::FS_READDIR`), from where its open
/// description's listing stands, or its first entry for
/// [`ReaddirFrom::Start`]. Returns the bytes the packed
/// [`tairix_abi::DirEntry`] records occupy, `0` at the end; walk them with
/// [`tairix_abi::fs::DirEntries`], or let [`Dir::read_all`] read every batch.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the descriptor is not the
/// caller's, the node is not a directory the caller may list, the next
/// record alone does not fit `buf` (`BufferTooSmall`), the path now names
/// another directory than the listing began on (`Stale`), or no filesystem
/// is mounted (`NotImplemented`).
pub fn fs_readdir(fd: u32, buf: &mut [u8], from: ReaddirFrom) -> Result<usize, i64> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before writing it.
    // `buf` is a live exclusive `&mut [u8]` for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_READDIR,
            [
                u64::from(fd),
                ptr,
                buf.len() as u64,
                u64::from(from.as_u32()),
                0,
                0,
            ],
        )
    };
    count_result(ret, buf.len())
}

/// Arm a change watch on the open directory descriptor `fd`
/// (`SyscallNumber::FS_WATCH`), its wait-set member reporting at most once per
/// `latency_ns` (`docs/src/filesystem/watch.md`). Prefer [`Dir::watch`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the descriptor is not a
/// directory the caller may list, is already armed (`AlreadyExists`), the
/// caller's `dir-watches` limit is reached (`LimitExceeded`), or `latency_ns`
/// exceeds [`tairix_abi::DIR_WATCH_LATENCY_MAX_NS`] (`OutOfRange`).
pub fn fs_watch(fd: u32, latency_ns: u64) -> Result<(), i64> {
    // SAFETY: `raw_syscall` is always safe to invoke; the call carries no
    // pointer, and the kernel validates the descriptor and latency.
    let ret = unsafe { raw_syscall(NUM_FS_WATCH, [u64::from(fd), latency_ns, 0, 0, 0, 0]) };
    #[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno encoding.
    let signed = ret as i64;
    if signed < 0 {
        return Err(signed);
    }
    Ok(())
}

/// Drain the changes the watch on `fd` has recorded into `buf`
/// (`SyscallNumber::FS_WATCH_READ`), returning the length of the
/// [`tairix_abi::DirChangeBatch`] written. `buf` must hold at least
/// [`tairix_abi::DirChangeBatch::MIN_BUFFER`] bytes. Prefer
/// [`Dir::read_changes`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): no watch is armed on `fd`
/// (`NotFound`), `buf` is too small (`BufferTooSmall`), the names could not be
/// copied out (`OutOfMemory`) or `buf` is not the caller's to write. A
/// directory that can no longer be listed, or whose read faulted, is not an
/// error: the batch says so, as `Gone` or `Rescan`.
pub fn fs_watch_read(fd: u32, buf: &mut [u8]) -> Result<usize, i64> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before writing it.
    // `buf` is a live exclusive `&mut [u8]` for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_WATCH_READ,
            [u64::from(fd), ptr, buf.len() as u64, 0, 0, 0],
        )
    };
    count_result(ret, buf.len())
}

/// Read the structural metadata of the open descriptor `fd`
/// (`SyscallNumber::FS_STAT`).
///
/// The kernel fills the caller's [`FileStat`]-sized buffer from the VFS's
/// authorised view of the node; an undersized buffer fails closed. Prefer the
/// typed [`File::stat`], which decodes the record.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the descriptor is not the
/// caller's, the buffer is too small or faults, or no filesystem is mounted
/// (`NotImplemented`).
pub fn fs_stat_raw(fd: u32, out: &mut [u8]) -> Result<usize, i64> {
    let ptr = out.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before writing it.
    // `out` is a live exclusive `&mut [u8]` for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_FS_STAT, [u64::from(fd), ptr, out.len() as u64, 0, 0, 0]) };
    count_result(ret, out.len())
}

/// The decoded [`FileStat`] of the open descriptor `fd`.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of [`fs_stat_raw`], or
/// `-BufferTooSmall` if the kernel returns a short record.
fn stat_fd(fd: u32) -> Result<FileStat, i64> {
    let mut buf = [0u8; FileStat::WIRE_LEN];
    let n = fs_stat_raw(fd, &mut buf)?;
    if n < FileStat::WIRE_LEN {
        return Err(tairix_abi::Errno::BufferTooSmall.to_syscall());
    }
    FileStat::decode(&buf).map_err(Errno::to_syscall)
}

/// The space accounting of the volume the open descriptor `fd` lies on
/// (`SyscallNumber::FS_VOLUME_STATS`, the `fstatvfs(2)` shape). Prefer
/// [`File::volume_stats`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the descriptor is not the
/// caller's or lies on no volume (`NotSupported`); `-BufferTooSmall` for a
/// short record, and `-OutOfRange` for one that does not add up.
pub fn fs_volume_stats(fd: u32) -> Result<tairix_abi::driver::filesystem::VolumeStats, i64> {
    use tairix_abi::driver::filesystem::VolumeStats;
    let mut buf = [0u8; VolumeStats::WIRE_LEN];
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before writing it.
    // `buf` is a live exclusive local for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_VOLUME_STATS,
            [u64::from(fd), ptr, buf.len() as u64, 0, 0, 0],
        )
    };
    if count_result(ret, buf.len())? < VolumeStats::WIRE_LEN {
        return Err(tairix_abi::Errno::BufferTooSmall.to_syscall());
    }
    VolumeStats::from_le_bytes(&buf).map_err(Errno::to_syscall)
}

/// Read the settings document `which` as it stands into `out`: the
/// administrator's layer, else the image's default, read by the kernel itself
/// (`SyscallNumber::SYSTEM_CONFIG_READ`). `Ok(0)` where neither exists. A
/// buffer of the document's
/// [`max_len`](tairix_abi::driver_store::SystemConfigFile::max_len) holds any
/// answer.
///
/// # Errors
///
/// [`Errno::PermissionDenied`] for the network document, which only the
/// settings service reads; [`Errno::NotImplemented`] while the
/// administrator's layer is not served; [`Errno::LengthOutOfRange`] for a
/// document past the bound, or a count past `out`;
/// [`Errno::BufferTooSmall`] for an `out` shorter than the document; any
/// error reading the store.
pub fn system_config_read(
    which: tairix_abi::driver_store::SystemConfigFile,
    out: &mut [u8],
) -> Result<usize, Errno> {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(out, len)` pair against the caller's address space before writing at
    // most `out.len()` bytes of it, and `out` is a live exclusive borrow for
    // the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_SYSTEM_CONFIG_READ,
            [
                u64::from(which.as_u8()),
                out.as_mut_ptr() as u64,
                out.len() as u64,
                0,
                0,
                0,
            ],
        )
    };
    let len = count_result(ret, usize::MAX).map_err(Errno::from_syscall)?;
    (len <= out.len())
        .then_some(len)
        .ok_or(Errno::LengthOutOfRange)
}

/// Set the length of the regular file open at descriptor `fd` to `size`
/// bytes (`SyscallNumber::FS_TRUNCATE`).
///
/// Truncation is a write: the handle must have been opened for writing, the
/// mount must be writable, and the node must be a regular file — each checked
/// kernel-side. Returns `0` on success or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn fs_truncate(fd: u32, size: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `fs_truncate` takes no
    // memory operand, only the descriptor and the new size.
    let ret = unsafe { raw_syscall(NUM_FS_TRUNCATE, [u64::from(fd), size, 0, 0, 0, 0]) };
    ret as i64
}

/// Where the next region of `region`'s kind begins at or after `offset` of
/// the file open at descriptor `fd` (`SyscallNumber::FS_SEEK_REGION`): the
/// `SEEK_DATA` / `SEEK_HOLE` pair.
///
/// Returns the offset, or `-errno`: `-NoData` when there is none — the offset
/// is at or past the end, or only holes follow it.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 offset-or-errno encoding.
pub fn fs_seek_region(fd: u32, offset: u64, region: tairix_abi::SeekRegion) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `fs_seek_region` takes
    // no memory operand, only the descriptor, the offset and the kind.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_SEEK_REGION,
            [u64::from(fd), offset, u64::from(region.as_u32()), 0, 0, 0],
        )
    };
    ret as i64
}

/// Punch a hole of `len` bytes at `offset` in the file open at descriptor
/// `fd` (`SyscallNumber::FS_PUNCH`): the range reads as zeros and its storage
/// is released, the file's length unchanged.
///
/// The handle must have been opened for writing. Returns `0`, or `-errno`:
/// `-NotSupported` where the volume's format keeps no holes.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn fs_punch(fd: u32, offset: u64, len: u64) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `fs_punch` takes no
    // memory operand, only the descriptor and the range.
    let ret = unsafe { raw_syscall(NUM_FS_PUNCH, [u64::from(fd), offset, len, 0, 0, 0]) };
    ret as i64
}

/// Flush the pending writes of the volume the descriptor `fd` is on to its
/// backing store (`SyscallNumber::FS_SYNC`).
///
/// `fd` must be one of the caller's own live handles (a forged or foreign
/// number fails closed); a catalog descriptor has nothing to flush. Returns
/// `0` on success or `-errno`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
pub fn fs_sync(fd: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; `fs_sync` takes no
    // memory operand, only the descriptor proving the caller holds a live
    // handle on the mounted volume.
    let ret = unsafe { raw_syscall(NUM_FS_SYNC, [u64::from(fd), 0, 0, 0, 0, 0]) };
    ret as i64
}

/// Create a directory at `path` (`SyscallNumber::FS_MKDIR`), a relative
/// `path` resolved from the working directory, born with `mode` less the
/// process's [`umask`].
///
/// The kernel resolves the parent and authorises the create through the
/// secured VFS under the caller's attested identity (an existing path, a
/// read-only mount, a permission denial, or a `mode` past
/// [`tairix_abi::FS_MODE_MASK`] fails closed); a directory made in a
/// set-group-ID directory takes that directory's group and bit. Returns `0`
/// on success or `-errno`.
#[must_use]
pub fn fs_mkdir(path: &[u8], mode: u32) -> i64 {
    fs_mkdir_at(FD_CWD, path, mode)
}

/// [`fs_mkdir`] with a relative `path` resolved from `dirfd`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_mkdir_at(dirfd: u32, path: &[u8], mode: u32) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's `(address, len)` pair against the caller's address space before
    // reading it, and `path` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_MKDIR,
            [
                u64::from(dirfd),
                address(path),
                path.len() as u64,
                u64::from(mode),
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Replace this process's file mode creation mask with `mask`
/// (`SyscallNumber::FS_UMASK`), answering the mask it replaced.
///
/// A file or directory the process creates is born without the bits its mask
/// holds, and a child launched afterwards starts with the same mask. Only the
/// permission bits are a mask's, as POSIX's `umask` takes them, so the call is
/// never refused.
#[must_use]
pub fn umask(mask: u32) -> u32 {
    fs_umask(mask & tairix_abi::fs::FS_PERMISSION_BITS)
}

/// This process's file mode creation mask, left as it is
/// (`SyscallNumber::FS_UMASK` asked [`tairix_abi::fs::FS_UMASK_QUERY`]).
#[must_use]
pub fn umask_get() -> u32 {
    fs_umask(tairix_abi::fs::FS_UMASK_QUERY)
}

/// One `fs_umask` call, its answer read as a mask. The kernel answers one
/// within `0o777`; anything else reads as the mask that withholds every bit,
/// so a garbled answer never grants one.
fn fs_umask(mask: u32) -> u32 {
    use tairix_abi::fs::FS_PERMISSION_BITS;
    // SAFETY: `raw_syscall` is always safe to invoke; `fs_umask` takes one
    // by-value mask and no memory operand.
    let ret = unsafe { raw_syscall(NUM_FS_UMASK, [u64::from(mask), 0, 0, 0, 0, 0]) };
    u32::try_from(ret)
        .ok()
        .filter(|answer| answer & !FS_PERMISSION_BITS == 0)
        .unwrap_or(FS_PERMISSION_BITS)
}

/// Remove the file or empty directory at `path` (`SyscallNumber::FS_UNLINK`),
/// a relative `path` resolved from the working directory.
///
/// With [`UnlinkFlags::DIRECTORY`] the removal succeeds only when the name is
/// an (empty) directory — the atomic `rmdir` posture, decided by the
/// filesystem under its own lock; a non-directory is refused with the
/// dedicated `Errno::NotADirectory`. [`UnlinkFlags::empty`] removes the named
/// file or (empty) directory.
///
/// The kernel authorises the removal through the secured VFS under the
/// caller's attested identity (a missing path, a non-empty directory, a
/// read-only mount, or a permission denial fails closed). Returns `0` on
/// success or `-errno`.
#[must_use]
pub fn fs_unlink(path: &[u8], flags: UnlinkFlags) -> i64 {
    fs_unlink_at(FD_CWD, path, flags, None)
}

/// [`fs_unlink`] with a relative `path` resolved from `dirfd`, and `expect`
/// — required by an `EXPECT_*` flag, and only with one — checked under the
/// volume's lock: a name no longer holding the node it describes is refused
/// with `Errno::Stale`, changing nothing.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_unlink_at(dirfd: u32, path: &[u8], flags: UnlinkFlags, expect: Option<&NodeExpect>) -> i64 {
    let expected = expect.map(NodeExpect::to_le_bytes);
    let expected_at = expected.as_ref().map_or(0, |record| address(record));
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's `(address, len)` pair and copies the expectation record from the
    // caller's address space before acting. `path` and `expected` are live
    // for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_UNLINK,
            [
                u64::from(dirfd),
                address(path),
                path.len() as u64,
                u64::from(flags.bits()),
                expected_at,
                0,
            ],
        )
    };
    ret as i64
}

/// Move the file or directory at `src` to `dst` (`SyscallNumber::FS_RENAME`),
/// relative paths resolved from the working directory.
///
/// Both paths must resolve under the same mounted volume. The kernel
/// authorises the move through the secured VFS under the caller's attested
/// identity (a missing source, a non-empty directory destination, a
/// directory-into-its-own-subtree move, a read-only mount, or a permission
/// denial fails closed; a cross-mount move is refused with the dedicated
/// `Errno::CrossVolume`, the `EXDEV` equivalent a mover falls back to
/// copy-then-remove on). With [`RenameFlags::NO_REPLACE`] an occupied
/// destination refuses the move with `Errno::AlreadyExists` instead of being
/// replaced. Returns `0` on success or `-errno`.
#[must_use]
pub fn fs_rename(src: &[u8], dst: &[u8], flags: RenameFlags) -> i64 {
    fs_rename_at(FD_CWD, src, FD_CWD, dst, flags, None)
}

/// [`fs_rename`] with `src` resolved from `src_dir` and `dst` from `dst_dir`,
/// and `expect` describing the source as [`fs_unlink_at`] reads it.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_rename_at(
    src_dir: u32,
    src: &[u8],
    dst_dir: u32,
    dst: &[u8],
    flags: RenameFlags,
    expect: Option<&NodeExpect>,
) -> i64 {
    let (Some(from), Some(to)) = (path_at(src_dir, src), path_at(dst_dir, dst)) else {
        return Errno::LengthOutOfRange.to_syscall();
    };
    let expected = expect.map(NodeExpect::to_le_bytes);
    let expected_at = expected.as_ref().map_or(0, |record| address(record));
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel copies both
    // `PathAt` records and the expectation record from the caller's address
    // space, and validates the paths they name, before acting. The records
    // and the paths they point at are live for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_RENAME,
            [
                address(&from),
                address(&to),
                u64::from(flags.bits()),
                expected_at,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Create a symbolic link at `link` whose stored target is `target`
/// (`SyscallNumber::FS_SYMLINK`, the `symlink(2)` shape), a relative `link`
/// resolved from the working directory.
///
/// `target` is the link's **body**, not a path the kernel walks: it is stored
/// verbatim, may be relative, may carry `.`/`..`, and is never resolved at
/// creation — so the call authorises only the right to create a name in the
/// link's own parent, and the resulting link may legitimately dangle. It
/// carries at most [`tairix_abi::FS_SYMLINK_MAX`] bytes and must be valid
/// UTF-8 that satisfies the kernel's link-target grammar; anything else is
/// refused rather than stored.
///
/// Creating a link grants no authority over what it names: every later *use*
/// re-authorises each component under the caller's attested identity. A
/// format with no link object type refuses with `Errno::NotSupported` rather
/// than approximating one. Returns `0` on success or `-errno`.
#[must_use]
pub fn fs_symlink(target: &[u8], link: &[u8]) -> i64 {
    fs_symlink_at(target, FD_CWD, link)
}

/// [`fs_symlink`] with a relative `link` resolved from `dirfd`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_symlink_at(target: &[u8], dirfd: u32, link: &[u8]) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(address, len)` pairs against the caller's address space before
    // reading them. `target` and `link` are live shared slices for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_SYMLINK,
            [
                address(target),
                target.len() as u64,
                u64::from(dirfd),
                address(link),
                link.len() as u64,
                0,
            ],
        )
    };
    ret as i64
}

/// Add `link` as a second name for the node `existing` already names
/// (`SyscallNumber::FS_LINK`, the `link(2)` shape), relative paths resolved
/// from the working directory.
///
/// A hard link, not a symbolic one: both names reach the same node, so a
/// write through either is visible through the other and the node's storage
/// survives until the last name is unlinked. With an empty `flags` **neither
/// final component is followed** — the node that gains a name is the one
/// spelled, never one a symbolic link redirects to (POSIX `link()`).
/// [`LinkFlags::FOLLOW`] is the `linkat(AT_SYMLINK_FOLLOW)` posture,
/// resolving the existing name's final link; the new name is never followed
/// under either.
///
/// Both paths must lie on one mounted volume (`Errno::CrossVolume`
/// otherwise), a directory is refused (`Errno::IsADirectory`), a node whose
/// format-recorded name count would overflow is refused
/// (`Errno::TooManyLinks`), and a format holding one name per node refuses
/// with `Errno::NotSupported`. The new name confers no authority the caller
/// did not already hold over the node. Returns `0` on success or `-errno`.
#[must_use]
pub fn fs_link(existing: &[u8], link: &[u8], flags: LinkFlags) -> i64 {
    fs_link_at(FD_CWD, existing, FD_CWD, link, flags)
}

/// [`fs_link`] with `existing` resolved from `existing_dir` and `link` from
/// `link_dir`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_link_at(
    existing_dir: u32,
    existing: &[u8],
    link_dir: u32,
    link: &[u8],
    flags: LinkFlags,
) -> i64 {
    let (Some(from), Some(to)) = (path_at(existing_dir, existing), path_at(link_dir, link)) else {
        return Errno::LengthOutOfRange.to_syscall();
    };
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel copies both
    // `PathAt` records from the caller's address space and validates the
    // paths they name before acting. The records and the paths they point at
    // are live for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_LINK,
            [
                address(&from),
                address(&to),
                u64::from(flags.bits()),
                0,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Read the stored target of the symbolic link at `path` into `out`
/// (`SyscallNumber::FS_READLINK`, the `readlink(2)` shape), a relative `path`
/// resolved from the working directory.
///
/// The final component is never followed — the call is about the link
/// itself — and the target comes back exactly as it was stored, still
/// unresolved. Returns the target's byte length on success or `-errno`:
/// `Errno::OutOfRange` when `path` names anything but a symbolic link,
/// `Errno::NotSupported` on a mount whose format stores no links, and
/// `Errno::BufferTooSmall` when `out` cannot hold the whole target — never a
/// truncated one, which would name somewhere else entirely, so the caller
/// retries with a larger buffer.
#[must_use]
pub fn fs_readlink(path: &[u8], out: &mut [u8]) -> i64 {
    fs_readlink_at(FD_CWD, path, out)
}

/// [`fs_readlink`] with a relative `path` resolved from `dirfd`.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (length, else -errno).
fn fs_readlink_at(dirfd: u32, path: &[u8], out: &mut [u8]) -> i64 {
    let out_ptr = out.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(address, len)` pairs against the caller's address space before
    // touching them, and writes at most `out.len()` bytes. Both slices are
    // live for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_READLINK,
            [
                u64::from(dirfd),
                address(path),
                path.len() as u64,
                out_ptr,
                out.len() as u64,
                0,
            ],
        )
    };
    ret as i64
}

/// Canonicalise `path` into `out` (`SyscallNumber::FS_REALPATH`, the
/// `realpath(3)` shape), a relative `path` resolved from the working
/// directory.
///
/// The kernel resolves every component itself — each symbolic link followed,
/// each `..` applied to the nodes the walk really traversed, search
/// permission required on every directory passed through — so the answer
/// holds no `.`, no `..`, and no link, and is a path the same kernel would
/// accept back. A tool must **not** canonicalise for itself: a userland walk
/// that disagreed by one rule would print a path the kernel resolves
/// elsewhere.
///
/// `mode` chooses how much of the path must exist: the three readings are
/// GNU's `-e`, `-f`, and `-m`. Returns the canonical path's byte length on
/// success or `-errno`: `Errno::NotFound` when `mode` requires a component
/// that is absent, `Errno::LinkLoop` for a cycle or an over-budget chain,
/// and `Errno::BufferTooSmall` when `out` cannot hold the whole path —
/// never a prefix, which would name a different node, so the caller retries
/// with a larger buffer.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (length, else -errno).
pub fn fs_realpath(path: &[u8], out: &mut [u8], mode: tairix_abi::RealpathMode) -> i64 {
    let out_ptr = out.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(address, len)` pairs against the caller's address space before
    // touching them, and writes at most `out.len()` bytes. Both slices are
    // live for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_REALPATH,
            [
                u64::from(FD_CWD),
                address(path),
                path.len() as u64,
                out_ptr,
                out.len() as u64,
                u64::from(mode.as_u32()),
            ],
        )
    };
    ret as i64
}

/// `path` canonicalised by the kernel ([`fs_realpath`]), as text.
///
/// # Errors
///
/// The kernel's refusal; [`Errno::OutOfMemory`] when the heap cannot hold
/// the answer; [`Errno::OutOfRange`] for an answer that is not UTF-8 — a path
/// the ABI hands back is UTF-8 by contract, so one that is not is a corrupt
/// record, refused rather than shown with replacement characters.
pub fn realpath(
    path: &str,
    mode: tairix_abi::RealpathMode,
) -> Result<alloc::string::String, Errno> {
    // The ABI's own path bound, so one call always suffices.
    let mut buf = answer_buffer(tairix_abi::fs::FS_PATH_MAX)?;
    let ret = fs_realpath(path.as_bytes(), &mut buf, mode);
    text_answer(ret, &buf)
}

/// The stored target of the symbolic link at `path` ([`fs_readlink`]), as
/// text.
///
/// # Errors
///
/// The kernel's refusal; [`Errno::OutOfMemory`] when the heap cannot hold
/// the answer; [`Errno::OutOfRange`] for a target that is not UTF-8 — the
/// kernel checks a target's grammar before storing it, so one that is not is
/// a corrupt or hostile volume, refused rather than copied onward lossily.
pub fn readlink(path: &str) -> Result<alloc::string::String, Errno> {
    link_target(FD_CWD, path.as_bytes())
}

/// [`readlink`] with a relative `path` resolved from `dirfd`.
fn link_target(dirfd: u32, path: &[u8]) -> Result<alloc::string::String, Errno> {
    // The ABI's own target bound, so one call always suffices.
    let mut buf = answer_buffer(tairix_abi::fs::FS_SYMLINK_MAX)?;
    let ret = fs_readlink_at(dirfd, path, &mut buf);
    text_answer(ret, &buf)
}

/// A buffer for an answer of at most `len` bytes, reserved without aborting.
fn answer_buffer(len: usize) -> Result<alloc::vec::Vec<u8>, Errno> {
    let mut buf = alloc::vec::Vec::new();
    if tairix_util::fallible::grow_to(&mut buf, len, 0) {
        Ok(buf)
    } else {
        Err(Errno::OutOfMemory)
    }
}

/// The text a `(length, else -errno)` syscall wrote into `buf`.
fn text_answer(ret: i64, buf: &[u8]) -> Result<alloc::string::String, Errno> {
    if ret < 0 {
        return Err(Errno::from_syscall(ret));
    }
    let len = usize::try_from(ret).map_err(|_| Errno::OutOfRange)?;
    let bytes = buf.get(..len).ok_or(Errno::OutOfRange)?;
    let text = core::str::from_utf8(bytes).map_err(|_| Errno::OutOfRange)?;
    Ok(alloc::string::String::from(text))
}

/// Set the permission bits of the file or directory at `path` to `mode`
/// (`SyscallNumber::FS_SET_MODE`, the `chmod(2)` shape), a relative `path`
/// resolved from the working directory and a final link followed.
///
/// `mode` carries at most [`tairix_abi::FS_MODE_MASK`] (the
/// owner/group/other `rwx` triads plus the setuid/setgid/sticky bits); any
/// higher bit is refused at dispatch with `Errno::OutOfRange` — never
/// silently masked. The kernel authorises the change through the secured
/// VFS under the caller's attested identity: only the inode's **owner** may
/// change its mode, the covering mount must be writable, and ownership,
/// ACL, and capability gate are untouched. Returns `0` on success or
/// `-errno`.
#[must_use]
pub fn fs_set_mode(path: &[u8], mode: u32) -> i64 {
    fs_set_mode_at(FD_CWD, path, mode, AtFlags::empty())
}

/// [`fs_set_mode`] with a relative `path` resolved from `dirfd`:
/// [`AtFlags::NO_FOLLOW`] sets a final link's own bits, and
/// [`AtFlags::EMPTY_PATH`] with an empty `path` those of `dirfd`'s own node.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_set_mode_at(dirfd: u32, path: &[u8], mode: u32, flags: AtFlags) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's `(address, len)` pair against the caller's address space before
    // reading it, and `path` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_SET_MODE,
            [
                u64::from(dirfd),
                path_or_null(path, flags),
                path.len() as u64,
                u64::from(mode),
                u64::from(flags.bits()),
                0,
            ],
        )
    };
    ret as i64
}

/// Change the access and modification times of the node at `path` as
/// `change` asks (`SyscallNumber::FS_SET_TIMES`, the `utimensat(2)` shape), a
/// relative `path` resolved from the working directory and a final link
/// followed, answering how exactly the volume kept them.
///
/// Stamping both times now needs ownership or write access, and any other
/// change ownership — or, of a node whose format records no owner, write
/// access; the metadata-change time moves with any change. An instant the
/// volume cannot keep is `-TimestampOutOfRange` unless `change` asks for the
/// nearest it can, which is then answered [`TimesKept::Nearest`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`).
pub fn fs_set_times(path: &[u8], change: &TimesChange) -> Result<TimesKept, i64> {
    fs_set_times_at(FD_CWD, path, change, AtFlags::empty())
}

/// [`fs_set_times`] with a relative `path` resolved from `dirfd`:
/// [`AtFlags::NO_FOLLOW`] changes a final link's own times, and
/// [`AtFlags::EMPTY_PATH`] with an empty `path` those of `dirfd`'s own node.
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 word-or-errno encoding (a `TimesKept` word, else -errno).
fn fs_set_times_at(
    dirfd: u32,
    path: &[u8],
    change: &TimesChange,
    flags: AtFlags,
) -> Result<TimesKept, i64> {
    let record = change.to_le_bytes();
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's and the record's `(address, len)` pairs against the caller's
    // address space before reading them, and both are live for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_SET_TIMES,
            [
                u64::from(dirfd),
                path_or_null(path, flags),
                path.len() as u64,
                record.as_ptr() as u64,
                record.len() as u64,
                u64::from(flags.bits()),
            ],
        )
    } as i64;
    if ret < 0 {
        return Err(ret);
    }
    TimesKept::from_u64(ret.unsigned_abs()).map_err(Errno::to_syscall)
}

/// Set the owning user and/or group of the file or directory at `path` to
/// `uid` / `gid` (`SyscallNumber::FS_SET_OWNER`, the `chown(2)` / `chgrp(2)`
/// shape), a relative `path` resolved from the working directory and a final
/// link followed.
///
/// Pass [`tairix_abi::FS_OWNER_UNCHANGED`] for either field to leave it
/// unchanged (so an owner-only or group-only change touches only the field
/// it names); a call leaving both is a no-op. The kernel authorises the
/// change through the secured VFS under the caller's attested identity:
/// reassigning the **uid**, or setting a **gid** the caller is not a member
/// of, requires `CAP_FS_CHOWN`; otherwise only the node's owner may change
/// the group, and only to a group they belong to. Any successful change
/// clears the setuid bit (and the setgid bit of a group-executable node),
/// and the covering mount must be writable. Returns `0` on success or
/// `-errno`.
#[must_use]
pub fn fs_set_owner(path: &[u8], uid: u32, gid: u32) -> i64 {
    fs_set_owner_at(FD_CWD, path, uid, gid, AtFlags::empty())
}

/// [`fs_set_owner`] with a relative `path` resolved from `dirfd`, `flags` as
/// [`fs_set_mode_at`] reads them.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_set_owner_at(dirfd: u32, path: &[u8], uid: u32, gid: u32, flags: AtFlags) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's `(address, len)` pair against the caller's address space before
    // reading it, and `path` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_SET_OWNER,
            [
                u64::from(dirfd),
                path_or_null(path, flags),
                path.len() as u64,
                u64::from(uid),
                u64::from(gid),
                u64::from(flags.bits()),
            ],
        )
    };
    ret as i64
}

/// Read the extended attribute `key` of the node the descriptor `fd` holds
/// into `value_out` (`SyscallNumber::FS_ATTR_GET`, the `fgetxattr(2)`
/// shape).
///
/// `key` is a `lib/fsmeta`-grammar `namespace.rest` key of
/// `1..=`[`tairix_abi::FS_ATTR_KEY_MAX`] bytes. Returns the value's byte
/// count (a value may be empty), or `-errno`: `Errno::NoData` when the node
/// carries no such attribute, `Errno::BufferTooSmall` when the value does
/// not fit `value_out` (never truncated), `Errno::NotSupported` on a mount
/// whose format stores no attributes. The kernel authorises the read as a
/// byte read through `fd` is — as the identity the descriptor carries, when it
/// is open for reading — else as the caller: read permission on the node,
/// privileged namespaces refused.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding.
pub fn fs_attr_get(fd: u32, key: &[u8], value_out: &mut [u8]) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(address, len)` pairs against the caller's address space before
    // touching them, and writes at most `value_out.len()` bytes. Both buffers
    // are live for the duration of the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_ATTR_GET,
            [
                u64::from(fd),
                address(key),
                key.len() as u64,
                value_out.as_mut_ptr() as usize as u64,
                value_out.len() as u64,
                0,
            ],
        )
    };
    ret as i64
}

/// Set (insert or replace) the extended attribute `key` of the node the
/// descriptor `fd` holds to `value` (`SyscallNumber::FS_ATTR_SET`, the
/// `fsetxattr(2)` shape).
///
/// `value` carries at most [`tairix_abi::FS_ATTR_VALUE_MAX`] opaque bytes;
/// a larger payload is refused at dispatch with `Errno::LengthOutOfRange`.
/// The write is one copy-on-write transaction. Returns `0` on success or
/// `-errno` (`Errno::NoSpace` at the per-inode bounds,
/// `Errno::NotSupported` on a mount without attribute storage, and the
/// caller's own refusals — write permission on the node, a writable mount,
/// privileged namespaces refused).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding.
pub fn fs_attr_set(fd: u32, key: &[u8], value: &[u8]) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // both `(address, len)` pairs against the caller's address space before
    // reading them. Both buffers are live shared slices for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_ATTR_SET,
            [
                u64::from(fd),
                address(key),
                key.len() as u64,
                address(value),
                value.len() as u64,
                0,
            ],
        )
    };
    ret as i64
}

/// Yield the `index`-th visible extended-attribute key of the node the
/// descriptor `fd` holds into `key_out` (`SyscallNumber::FS_ATTR_LIST`).
///
/// Returns the key's byte count, `0` once `index` is past the last visible
/// attribute (a real key is never empty), or `-errno`. It is authorised as
/// [`fs_attr_get`] is, and keys whose namespace that identity may not read are
/// omitted, never revealed.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding.
pub fn fs_attr_list(fd: u32, index: u64, key_out: &mut [u8]) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(address, len)` pair against the caller's address space before writing
    // at most `key_out.len()` bytes, and `key_out` is live for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_ATTR_LIST,
            [
                u64::from(fd),
                index,
                key_out.as_mut_ptr() as usize as u64,
                key_out.len() as u64,
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Remove the extended attribute `key` from the node the descriptor `fd`
/// holds (`SyscallNumber::FS_ATTR_REMOVE`, the `fremovexattr(2)` shape).
///
/// Returns `0` on success or `-errno` (`Errno::NoData` when no such
/// attribute is stored, `Errno::NotSupported` on a mount without attribute
/// storage, and the caller's own refusals).
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding.
pub fn fs_attr_remove(fd: u32, key: &[u8]) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(address, len)` pair against the caller's address space before reading
    // it, and `key` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_ATTR_REMOVE,
            [u64::from(fd), address(key), key.len() as u64, 0, 0, 0],
        )
    };
    ret as i64
}

/// Change the calling process's working directory to `path`
/// (`SyscallNumber::FS_CHDIR`), a relative `path` resolved from the working
/// directory.
///
/// The kernel resolves `path` and requires a directory the caller may search,
/// under the caller's attested identity, gated on
/// [`tairix_abi::CapabilityId::FS_ACCESS`]; the working directory then holds
/// that directory itself, so it follows the directory wherever it is moved.
/// A refusal leaves the working directory unchanged. Returns `0` on success
/// or `-errno`.
#[must_use]
pub fn fs_chdir(path: &[u8]) -> i64 {
    fs_chdir_at(FD_CWD, path, AtFlags::empty())
}

/// [`fs_chdir`] with a relative `path` resolved from `dirfd`;
/// [`AtFlags::EMPTY_PATH`] with an empty `path` enters `dirfd`'s own
/// directory.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_chdir_at(dirfd: u32, path: &[u8], flags: AtFlags) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's `(address, len)` pair against the caller's address space before
    // reading it, and `path` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_CHDIR,
            [
                u64::from(dirfd),
                path_or_null(path, flags),
                path.len() as u64,
                u64::from(flags.bits()),
                0,
                0,
            ],
        )
    };
    ret as i64
}

/// Whether the caller may reach the node at `path` as `want` asks
/// (`SyscallNumber::FS_ACCESS`), a relative `path` resolved from the working
/// directory and a final link followed unless `flags` carry
/// [`AtFlags::NO_FOLLOW`].
///
/// The answer is the caller's own: the node's mode bits, ACL and capability
/// gate under the caller's identity, then the mount's flags — writing on a
/// read-only mount is `ReadOnly`, running a file on a `noexec` one
/// `PermissionDenied`. An empty `want` asks only that the node exists. It
/// answers what holds now, so it decides what a program asks or shows, never
/// whether a later call is allowed: the kernel checks that call again.
///
/// # Errors
///
/// The raw `-errno` the kernel refused with.
pub fn access(path: &[u8], want: Access, flags: AtFlags) -> Result<(), i64> {
    errno_result(fs_access_at(FD_CWD, path, want, flags))
}

/// [`access`] with a relative `path` resolved from `dirfd`;
/// [`AtFlags::EMPTY_PATH`] with an empty `path` asks about `dirfd`'s own node
/// under that descriptor's authority.
#[must_use]
#[allow(clippy::cast_possible_wrap)] // The kernel guarantees the i64 errno-result encoding (0, else -errno).
fn fs_access_at(dirfd: u32, path: &[u8], want: Access, flags: AtFlags) -> i64 {
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // path's `(address, len)` pair against the caller's address space before
    // reading it, and `path` is a live shared slice for the call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_ACCESS,
            [
                u64::from(dirfd),
                path_or_null(path, flags),
                path.len() as u64,
                u64::from(want.bits()),
                u64::from(flags.bits()),
                0,
            ],
        )
    };
    ret as i64
}

/// Read the calling process's working directory — the absolute path that
/// names it now, however it has moved — into `buf`
/// (`SyscallNumber::FS_GETCWD`), returning the number of bytes written.
///
/// The whole path is delivered or none: a `buf` too small to hold it fails
/// closed with `BufferTooSmall` (the path is never truncated); the caller
/// grows `buf` and retries. Asks `CAP_FS_ACCESS`.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): the buffer is too small
/// (`BufferTooSmall`), the directory has been removed (`NotFound`), the
/// caller lacks the capability or may not search a directory above it
/// (`PermissionDenied`), the buffer pointer faults, or no filesystem is
/// mounted (`NotImplemented`).
pub fn fs_getcwd(buf: &mut [u8]) -> Result<usize, i64> {
    let ptr = buf.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates the
    // `(buf, len)` pair against the caller's address space before writing it.
    // `buf` is a live exclusive `&mut [u8]` for the duration of the call.
    let ret = unsafe { raw_syscall(NUM_FS_GETCWD, [ptr, buf.len() as u64, 0, 0, 0, 0]) };
    count_result(ret, buf.len())
}

/// Take or release an advisory byte-range lock on the file behind `fd`
/// ([`SyscallNumber::FS_LOCK`]).
///
/// The lock belongs to the descriptor's *open file description*: a
/// duplicated or spawn-inherited descriptor shares it, a second
/// [`fs_open`] of the same file is a separate owner that conflicts, and it
/// releases when the last descriptor on the description closes — which a
/// process exit does for all of them.
///
/// Prefer the [`File`] methods; this is the raw form for a caller holding a
/// bare descriptor number.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): `WouldBlock` for a
/// [`LockFlags::NONBLOCK`] request that would have waited, `Deadlock` when
/// waiting would close a cycle of waiters, `TimedOut` at the deadline,
/// `Interrupted` when a signal unwound the wait, `LimitExceeded` at the
/// process's `file-locks` bound, `PermissionDenied` when the descriptor was
/// not opened for the access the mode asserts, and `NotSupported` for a
/// descriptor with no file to lock.
pub fn fs_lock(
    fd: u32,
    mode: LockMode,
    flags: LockFlags,
    range: LockRange,
    timeout_ns: u64,
) -> Result<(), i64> {
    // SAFETY: `raw_syscall` is always safe to invoke; every argument is a
    // scalar the kernel re-validates, and no pointer is passed.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_LOCK,
            [
                u64::from(fd),
                u64::from(mode.as_u32()),
                u64::from(flags.bits()),
                range.start(),
                range.wire_len(),
                timeout_ns,
            ],
        )
    };
    // A syscall result is a register: the ABI reads its bit pattern as a
    // signed value, so a negative one is `-errno`.
    let ret = i64::from_ne_bytes(ret.to_ne_bytes());
    if ret < 0 {
        return Err(ret);
    }
    Ok(())
}

/// Report the first advisory lock that would block `mode` over `range` on
/// the file behind `fd` ([`SyscallNumber::FS_LOCK_QUERY`]), or `None` when
/// the request would be granted.
///
/// The answer is a snapshot: it reserves nothing, and only [`fs_lock`] can
/// acquire the range.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`), or `OutOfRange` for a report
/// this build cannot decode.
pub fn fs_lock_query(
    fd: u32,
    mode: LockMode,
    range: LockRange,
) -> Result<Option<LockConflict>, i64> {
    let mut raw = [0u8; LockConflict::WIRE_LEN];
    let ptr = raw.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(out, out_cap)` pair against the caller's address space before
    // writing it, and `raw` is a live exclusive local for the whole call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_LOCK_QUERY,
            [
                u64::from(fd),
                u64::from(mode.as_u32()),
                range.start(),
                range.wire_len(),
                ptr,
                raw.len() as u64,
            ],
        )
    };
    let ret = i64::from_ne_bytes(ret.to_ne_bytes());
    if ret < 0 {
        return Err(ret);
    }
    // Zero bytes is the kernel's "nothing in the way", not a short write.
    if ret == 0 {
        return Ok(None);
    }
    LockConflict::from_le_bytes(&raw)
        .map(Some)
        .map_err(Errno::to_syscall)
}

/// Take, raise, lower or release the lease of the open file description
/// behind `fd` to `level`, or acknowledge a break of it
/// ([`SyscallNumber::FS_LEASE`], `plans/LEASES.md`).
///
/// # Errors
///
/// The raw negative kernel result (`-errno`): `PermissionDenied` for a file
/// the descriptor's identity does not own or a level the description's
/// access cannot carry, `Busy` while another process's open or a pending
/// break stands in the way of a raise, `NotSupported` for a descriptor no
/// lease can be held through, and `LimitExceeded` at the process's
/// `file-locks` bound.
pub fn fs_lease(fd: u32, level: tairix_abi::LeaseLevel) -> Result<(), i64> {
    // SAFETY: `raw_syscall` is always safe to invoke; both arguments are
    // scalars the kernel re-validates, and no pointer is passed.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_LEASE,
            [u64::from(fd), u64::from(level.bits()), 0, 0, 0, 0],
        )
    };
    let ret = i64::from_ne_bytes(ret.to_ne_bytes());
    if ret < 0 {
        return Err(ret);
    }
    Ok(())
}

/// Where the lease of the description behind `fd` stands
/// ([`SyscallNumber::FS_LEASE_QUERY`]).
///
/// # Errors
///
/// The raw negative kernel result (`-errno`), or `OutOfRange` for a status
/// this build cannot decode.
pub fn fs_lease_query(fd: u32) -> Result<tairix_abi::LeaseStatus, i64> {
    let mut raw = [0u8; tairix_abi::LeaseStatus::WIRE_LEN];
    let ptr = raw.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(out, out_cap)` pair against the caller's address space before
    // writing it, and `raw` is a live exclusive local for the whole call.
    let ret = unsafe {
        raw_syscall(
            NUM_FS_LEASE_QUERY,
            [u64::from(fd), ptr, raw.len() as u64, 0, 0, 0],
        )
    };
    let ret = i64::from_ne_bytes(ret.to_ne_bytes());
    if ret < 0 {
        return Err(ret);
    }
    tairix_abi::LeaseStatus::from_le_bytes(&raw).map_err(Errno::to_syscall)
}

/// Fill `out` with the caller's descriptors whose lease has a break pending
/// ([`SyscallNumber::FS_LEASE_BREAKS`]), answering how many records it
/// wrote: at most `out`'s length, the rest on a later call.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`), or `OutOfRange` for a record
/// this build cannot decode.
pub fn fs_lease_breaks(out: &mut [tairix_abi::LeaseBreakRecord]) -> Result<usize, i64> {
    const LEN: usize = tairix_abi::LeaseBreakRecord::WIRE_LEN;
    let mut raw = alloc::vec::Vec::new();
    raw.try_reserve_exact(out.len().saturating_mul(LEN))
        .map_err(|_| Errno::OutOfMemory.to_syscall())?;
    raw.resize(out.len() * LEN, 0);
    let ptr = raw.as_mut_ptr() as usize as u64;
    // SAFETY: `raw_syscall` is always safe to invoke; the kernel validates
    // the `(out, out_cap)` pair against the caller's address space before
    // writing it, and `raw` is a live exclusive local for the whole call.
    let ret = unsafe { raw_syscall(NUM_FS_LEASE_BREAKS, [ptr, raw.len() as u64, 0, 0, 0, 0]) };
    let ret = i64::from_ne_bytes(ret.to_ne_bytes());
    if ret < 0 {
        return Err(ret);
    }
    let written = usize::try_from(ret).unwrap_or(usize::MAX).min(out.len());
    for (slot, bytes) in out.iter_mut().zip(raw.as_chunks::<LEN>().0).take(written) {
        *slot = tairix_abi::LeaseBreakRecord::from_le_bytes(bytes).map_err(Errno::to_syscall)?;
    }
    Ok(written)
}

/// Whether `target` is spelled as a resource reference, which the resource
/// resolver answers rather than the filesystem.
fn names_resource(target: &[u8]) -> bool {
    core::str::from_utf8(target).is_ok_and(tairix_resref::names_resource_reference)
}

/// An open file or directory handle: an owned descriptor that issues
/// [`fs_close`] when dropped, so a handle is never leaked.
///
/// Construct one with [`File::open`] or [`File::create`] (or the
/// [`open`]/[`create`] free functions, or a [`Dir`]'s relative opens). The
/// handle's access is
/// fixed by the [`OpenFlags`] it was
/// opened with: a [`File::read_at`] against a handle opened without
/// [`OpenFlags::READ`], or a [`File::write_at`] without [`OpenFlags::WRITE`],
/// fails closed kernel-side. A program holds a descriptor, never a device.
#[derive(Debug)]
pub struct File {
    fd: u32,
}

/// [`File::open_preferring_write`]'s rule over `open`: the handle, and whether
/// it is writable. A write open is tried only where `may_write` says it
/// would be allowed.
fn writable_else_readable<F>(
    write: bool,
    may_write: impl FnOnce() -> bool,
    mut open: impl FnMut(OpenFlags) -> Result<F, Errno>,
) -> Result<(F, bool), Errno> {
    if write && may_write() {
        match open(OpenFlags::READ.union(OpenFlags::WRITE)) {
            Ok(file) => return Ok((file, true)),
            Err(Errno::PermissionDenied | Errno::ReadOnly) => {}
            Err(err) => return Err(err),
        }
    }
    Ok((open(OpenFlags::READ)?, false))
}

impl File {
    /// Open the named `target` with `flags`, returning the owned handle.
    ///
    /// The one shared spelling rule
    /// ([`tairix_resref::names_resource_reference`]) decides which world the
    /// name belongs to *before* any lookup: a filesystem path (absolute,
    /// dot-relative, an `Alias:/path` alias form, or any unregistered
    /// prefix) opens through [`fs_open`], while a resource reference
    /// (`sys:random`, `sys:null`, …) opens through [`resource_open`], the
    /// kernel's capability-checked resource resolver. Because the routing
    /// lives here — in the one open-by-name path every first-party program
    /// links — a resource reference works wherever a program accepts a file
    /// name; no tool carries a private copy of the rule.
    ///
    /// A spelling that names a reference — well-formed or not — is *never*
    /// retried as a filesystem lookup: the kernel resolver refuses a
    /// malformed or unauthorised reference and the refusal stands (fail
    /// closed), so a typo like `sys:null@` cannot silently read a file. A
    /// real on-disk file whose name contains `:` stays reachable as
    /// `./name`; a name that is not UTF-8 can never spell a reference and is
    /// always a path.
    ///
    /// It opens what exists: `flags` carrying [`OpenFlags::CREATE`] are
    /// refused before any call, since a node is created through
    /// [`File::create`], which names the mode it is born with.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) the [`fs_open`] or
    /// [`resource_open`] syscall returns on any refusal; `-OutOfRange` for
    /// `flags` that would create.
    pub fn open(target: &[u8], flags: OpenFlags) -> Result<Self, i64> {
        if flags.contains(OpenFlags::CREATE) {
            return Err(Errno::OutOfRange.to_syscall());
        }
        Self::open_named(target, flags, 0)
    }

    /// Open the named `target` with `flags`, creating it when it is absent:
    /// a new file is born with `mode` less the process's [`umask`], and an
    /// existing one keeps its own.
    ///
    /// The name is routed as [`File::open`] routes it, so a resource
    /// reference, which already exists, opens as itself and `mode` goes
    /// unused.
    ///
    /// # Errors
    ///
    /// As [`File::open`]; `-OutOfRange` for a `mode` past
    /// [`tairix_abi::FS_MODE_MASK`].
    pub fn create(target: &[u8], flags: OpenFlags, mode: u32) -> Result<Self, i64> {
        Self::open_named(target, flags.union(OpenFlags::CREATE), mode)
    }

    /// Open the named `target` read-write when `write` asks it and the caller
    /// may write it, read-only otherwise, answering whether it is open
    /// read-write: a file the caller may only read, or one on a read-only
    /// volume, is still theirs to read. Whether a file may be written is asked
    /// first, so neither costs a write open the kernel refuses; a resource
    /// reference is left to its resolver's answer to the open.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to open `target` read-only, or any refusal of the
    /// read-write open but those two.
    pub fn open_preferring_write(target: &[u8], write: bool) -> Result<(Self, bool), Errno> {
        let may_write =
            || names_resource(target) || access(target, Access::WRITE, AtFlags::empty()).is_ok();
        writable_else_readable(write, may_write, |flags| {
            Self::open(target, flags).map_err(Errno::from_syscall)
        })
    }

    /// The one routing of a name between the filesystem and the resource
    /// resolver, for an open and a create alike.
    fn open_named(target: &[u8], flags: OpenFlags, mode: u32) -> Result<Self, i64> {
        if names_resource(target) {
            return Self::open_resource(target, flags);
        }
        Self::from_open_result(fs_open(target, flags, mode))
    }

    /// Resolve the resource reference `reference` (e.g. `b"sys:random"`) and
    /// open it with `flags`, returning the owned handle.
    ///
    /// [`File::open`] routes here by spelling; this constructor is for a
    /// caller that has already classified its target (a shell holding a
    /// parsed redirection target) and must not re-run the rule.
    ///
    /// The returned handle reads and writes through the same [`File::read_at`]
    /// / [`File::write_at`] path a file handle uses; a resource is a
    /// sequential stream, so the byte offset those pass is ignored by the
    /// backing (each read of `sys:random` yields fresh bytes; `sys:null` reads
    /// as end of stream and accepts any write).
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) the [`resource_open`] syscall
    /// returns on any refusal (a malformed, unknown, or unauthorised
    /// reference, or one requesting access the resource does not offer).
    pub fn open_resource(reference: &[u8], flags: OpenFlags) -> Result<Self, i64> {
        Self::from_open_result(resource_open(reference, flags))
    }

    /// Redeem the one-shot delegation `handle` minted to this task and take
    /// ownership of the descriptor it installs ([`fd_redeem`]).
    ///
    /// The one owned redemption: a caller that redeemed by hand would have to
    /// remember its own [`fs_close`] on every path out, and the descriptor a
    /// delegation installs is exactly as leakable as one [`File::open`]
    /// returns. What the handle conveys was fixed when it was minted — a
    /// file's captured identity, the access it had opened and, writable, its
    /// extent ceiling, or a pipe end and its direction — so this adds no
    /// authority and takes no flags.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the redemption:
    /// `NotFound` for a handle that was never minted to this task, was
    /// already redeemed, or was minted to another (forgery is
    /// indistinguishable from absence), and `OutOfRange` on descriptor-space
    /// exhaustion, which leaves the grant pending for a retry.
    pub fn from_delegation(handle: u64) -> Result<Self, i64> {
        Self::from_open_result(fd_redeem(handle))
    }

    /// [`Self::from_delegation`], only if `grantor` minted the delegation
    /// ([`fd_redeem_from`]) — the redemption a service acting on another
    /// process's behalf makes.
    ///
    /// # Errors
    ///
    /// As [`Self::from_delegation`]; a handle `grantor` did not mint answers
    /// `NotFound` and stays pending.
    pub fn from_delegation_by(handle: u64, grantor: ProcId) -> Result<Self, i64> {
        Self::from_open_result(fd_redeem_from(handle, grantor))
    }

    /// A second handle on the file this one opened ([`fd_dup`]), sharing its
    /// access and cursor, each closing on its own drop.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result: `LimitExceeded` past the process's
    /// `open-files` bound, `OutOfMemory` without room for it.
    pub fn duplicate(&self) -> Result<Self, i64> {
        Self::from_open_result(fd_dup(self.fd))
    }

    /// Own `fd`, a descriptor this process already holds — one its launcher
    /// cloned in at spawn — so it closes once the handle drops rather than
    /// lingering with its access until the process exits.
    ///
    /// The caller gives the number up: nothing else may use or close it.
    #[must_use]
    pub const fn adopt(fd: u32) -> Self {
        Self { fd }
    }

    /// Wrap an open-family syscall result (`fs_open` / `resource_open`) as an
    /// owned handle, passing a negative `-errno` through unchanged.
    ///
    /// A non-negative result is a descriptor number, which the kernel always
    /// reports within `u32` (the descriptor space the per-process table
    /// allocates from); the conversion is exact.
    fn from_open_result(ret: i64) -> Result<Self, i64> {
        if ret < 0 {
            return Err(ret);
        }
        let fd = u32::try_from(ret).map_err(|_| tairix_abi::Errno::OutOfRange.to_syscall())?;
        Ok(Self { fd })
    }

    /// The raw descriptor number this handle owns.
    #[must_use]
    pub fn fd(&self) -> u32 {
        self.fd
    }

    /// Take an advisory lock of `mode` over `range`, waiting indefinitely
    /// for a conflicting holder to release it.
    ///
    /// The lock belongs to this handle's open file description, so it
    /// releases on the handle's [`Drop`] — and on the process exiting —
    /// without the caller having to unwind it on every error path.
    /// Re-locking a range this handle already holds converts it, so an
    /// upgrade from shared to exclusive (or back) is this same call.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) from [`fs_lock`]:
    /// `Deadlock` when waiting would close a cycle of waiters,
    /// `Interrupted` when a signal unwound the wait, `PermissionDenied` when
    /// the handle was not opened for the access the mode asserts.
    pub fn lock(&self, mode: LockMode, range: LockRange) -> Result<(), i64> {
        fs_lock(
            self.fd,
            mode,
            LockFlags::empty(),
            range,
            tairix_abi::NO_TIMEOUT_NS,
        )
    }

    /// Take an advisory lock of `mode` over `range` only if it is free now,
    /// reporting `WouldBlock` rather than waiting.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) from [`fs_lock`];
    /// `WouldBlock` when a conflicting holder has the range.
    pub fn try_lock(&self, mode: LockMode, range: LockRange) -> Result<(), i64> {
        fs_lock(
            self.fd,
            mode,
            LockFlags::NONBLOCK,
            range,
            tairix_abi::NO_TIMEOUT_NS,
        )
    }

    /// Take an advisory lock of `mode` over `range`, waiting at most
    /// `timeout_ns` nanoseconds.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) from [`fs_lock`];
    /// `TimedOut` when the deadline passed with the range still held.
    pub fn lock_timeout(
        &self,
        mode: LockMode,
        range: LockRange,
        timeout_ns: u64,
    ) -> Result<(), i64> {
        fs_lock(self.fd, mode, LockFlags::empty(), range, timeout_ns)
    }

    /// Release whatever this handle holds over `range`, whole or in part.
    ///
    /// Releasing a range nothing holds is not an error. Releasing the middle
    /// of a held range splits it, which costs a record and so is bounded by
    /// the process's `file-locks` limit; releasing the whole of a held range
    /// never is.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) from [`fs_lock`].
    pub fn unlock(&self, range: LockRange) -> Result<(), i64> {
        fs_lock(
            self.fd,
            LockMode::Unlock,
            LockFlags::empty(),
            range,
            tairix_abi::NO_TIMEOUT_NS,
        )
    }

    /// The first advisory lock that would block `mode` over `range`, or
    /// `None` when the request would be granted.
    ///
    /// A snapshot for diagnosis — "waiting on pid 412" — that reserves
    /// nothing.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) from [`fs_lock_query`].
    pub fn lock_conflict(
        &self,
        mode: LockMode,
        range: LockRange,
    ) -> Result<Option<LockConflict>, i64> {
        fs_lock_query(self.fd, mode, range)
    }

    /// Read into the whole of `buf` starting at byte `offset`, splitting the
    /// transfer into [`tairix_abi::FS_IO_MAX`]-sized syscalls, and return the
    /// number of bytes read (short of `buf.len()` at end of file).
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the first failing
    /// [`fs_read`].
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, i64> {
        io::Read::read_fill(&mut PositionalIo::new(self.fd, offset), buf).map_err(positional_errno)
    }

    /// Write the whole of `data` starting at byte `offset` (or appending, if
    /// the handle was opened with [`OpenFlags::APPEND`]), splitting the
    /// transfer into [`tairix_abi::FS_IO_MAX`]-sized syscalls, and return the
    /// number of bytes written.
    ///
    /// Stops early — returning the partial count — if a [`fs_write`] makes no
    /// progress, so a stalled write never loops forever.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the first failing
    /// [`fs_write`].
    pub fn write_at(&self, offset: u64, data: &[u8]) -> Result<usize, i64> {
        io::Write::write_drain(&mut PositionalIo::new(self.fd, offset), data)
            .map_err(positional_errno)
    }

    /// Report this handle's structural metadata.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the [`fs_stat_raw`]
    /// syscall, or [`tairix_abi::Errno::BufferTooSmall`] encoded as `-errno`
    /// if the kernel returns a short record.
    pub fn stat(&self) -> Result<FileStat, i64> {
        stat_fd(self.fd)
    }

    /// The space accounting of the volume this handle's node lies on.
    ///
    /// # Errors
    ///
    /// As [`fs_volume_stats`].
    pub fn volume_stats(&self) -> Result<tairix_abi::driver::filesystem::VolumeStats, i64> {
        fs_volume_stats(self.fd)
    }

    /// How long the regular file this handle holds is — or `None` for a
    /// handle on anything else, whose declared length says nothing about
    /// what a read gives. One `fs_stat`, which the descriptor's own backing
    /// authorises, so a holder with no filesystem capability can measure
    /// what it was handed.
    ///
    /// # Errors
    ///
    /// The kernel's refusal of the stat.
    pub fn regular_len(&self) -> Result<Option<u64>, tairix_abi::Errno> {
        let stat = self.stat().map_err(tairix_abi::Errno::from_syscall)?;
        Ok((stat.kind == tairix_abi::FileKind::Regular).then_some(stat.size))
    }

    /// Set this file's length to `size` bytes.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the [`fs_truncate`]
    /// syscall.
    pub fn truncate(&self, size: u64) -> Result<(), i64> {
        errno_result(fs_truncate(self.fd, size))
    }

    /// Where the next region of `region`'s kind begins at or after
    /// `offset`, or `None` when none does.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the [`fs_seek_region`]
    /// syscall, other than the `-NoData` that answers `None`.
    #[allow(clippy::cast_sign_loss)] // A non-negative result is an offset.
    pub fn seek_region(
        &self,
        offset: u64,
        region: tairix_abi::SeekRegion,
    ) -> Result<Option<u64>, i64> {
        let ret = fs_seek_region(self.fd, offset, region);
        if ret == Errno::NoData.to_syscall() {
            Ok(None)
        } else if ret < 0 {
            Err(ret)
        } else {
            Ok(Some(ret as u64))
        }
    }

    /// Punch a hole of `len` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the [`fs_punch`]
    /// syscall.
    pub fn punch(&self, offset: u64, len: u64) -> Result<(), i64> {
        errno_result(fs_punch(self.fd, offset, len))
    }

    /// Flush the pending writes of the volume this file is on to its backing
    /// store.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the [`fs_sync`] syscall.
    pub fn sync(&self) -> Result<(), i64> {
        errno_result(fs_sync(self.fd))
    }

    /// Give the node this handle holds the permission bits `mode`, under the
    /// rules [`fs_set_mode`] states: `fs_set_mode` through
    /// [`AtFlags::EMPTY_PATH`], so a name moved since the open is never
    /// reached.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn set_mode(&self, mode: u32) -> Result<(), i64> {
        errno_result(fs_set_mode_at(self.fd, &[], mode, AtFlags::EMPTY_PATH))
    }

    /// Change the times of the node this handle holds as `change` asks, under
    /// the rules [`fs_set_times`] states, through [`AtFlags::EMPTY_PATH`]. A
    /// handle granted with a ceiling that writes acts as its grantor.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn set_times(&self, change: &TimesChange) -> Result<TimesKept, i64> {
        fs_set_times_at(self.fd, &[], change, AtFlags::EMPTY_PATH)
    }

    /// Give the node this handle holds the owner `uid` and group `gid`, under
    /// the rules [`fs_set_owner`] states, through [`AtFlags::EMPTY_PATH`].
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn set_owner(&self, uid: u32, gid: u32) -> Result<(), i64> {
        errno_result(fs_set_owner_at(self.fd, &[], uid, gid, AtFlags::EMPTY_PATH))
    }

    /// Every visible extended-attribute key of the node this handle holds, in
    /// the backing's stable order.
    ///
    /// The one drain of [`fs_attr_list`]'s index iteration, so no tool
    /// re-derives its end-of-list rule: a return of `0` is the end (a stored
    /// key is never empty). Keys whose namespace the caller may not read never
    /// appear, and one the backing spelled as no UTF-8 is refused with
    /// `OutOfRange` rather than shown lossily.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the failing
    /// `fs_attr_list` — `-NotSupported` on a mount whose format stores no
    /// attributes, which a caller states rather than reporting an empty set —
    /// `-OutOfRange` for a malformed key, or `-OutOfMemory` when the keys
    /// cannot be held.
    pub fn attr_keys(&self) -> Result<alloc::vec::Vec<alloc::string::String>, i64> {
        let out_of_range = Errno::OutOfRange.to_syscall();
        let mut keys = alloc::vec::Vec::new();
        let mut buf = [0u8; tairix_abi::FS_ATTR_KEY_MAX];
        // Counted rather than ranged: the index saturates instead of
        // overflowing, so no answer the kernel could give panics the walk.
        let mut index = 0u64;
        loop {
            let ret = fs_attr_list(self.fd, index, &mut buf);
            if ret < 0 {
                return Err(ret);
            }
            let len = usize::try_from(ret).map_err(|_| out_of_range)?;
            if len == 0 {
                return Ok(keys);
            }
            let key = buf
                .get(..len)
                .and_then(|bytes| core::str::from_utf8(bytes).ok())
                .ok_or(out_of_range)?;
            let mut owned = alloc::string::String::new();
            owned
                .try_reserve_exact(key.len())
                .map_err(|_| out_of_memory())?;
            owned.push_str(key);
            keys.try_reserve(1).map_err(|_| out_of_memory())?;
            keys.push(owned);
            index = index.saturating_add(1);
        }
    }

    /// The value of the node's extended attribute `key`, as the opaque bytes
    /// it is stored as (a value may be empty).
    ///
    /// One read always suffices and nothing is ever truncated: a stored value
    /// never exceeds [`tairix_abi::FS_ATTR_VALUE_MAX`], the bound the
    /// dispatcher itself enforces.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the failing
    /// `fs_attr_get` — `-NoData` when the node carries no such attribute —
    /// `-OutOfRange` for a backing reporting more bytes than it was handed
    /// room for, or `-OutOfMemory` when the value cannot be held.
    pub fn attr_value(&self, key: &[u8]) -> Result<alloc::vec::Vec<u8>, i64> {
        let mut buf = answer_buffer(tairix_abi::FS_ATTR_VALUE_MAX).map_err(Errno::to_syscall)?;
        let ret = fs_attr_get(self.fd, key, &mut buf);
        if ret < 0 {
            return Err(ret);
        }
        let len = usize::try_from(ret)
            .ok()
            .filter(|&len| len <= buf.len())
            .ok_or(Errno::OutOfRange.to_syscall())?;
        buf.truncate(len);
        Ok(buf)
    }

    /// Set the node's extended attribute `key` to `value`, as [`fs_attr_set`]
    /// states.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn attr_set(&self, key: &[u8], value: &[u8]) -> Result<(), i64> {
        errno_result(fs_attr_set(self.fd, key, value))
    }

    /// Remove the node's extended attribute `key`, as [`fs_attr_remove`]
    /// states.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`): `-NoData` when no such
    /// attribute is stored.
    pub fn attr_remove(&self, key: &[u8]) -> Result<(), i64> {
        errno_result(fs_attr_remove(self.fd, key))
    }

    /// Whether the caller may reach the node this handle holds as `want`
    /// asks: [`access`] through [`AtFlags::EMPTY_PATH`], answered under this
    /// descriptor's authority.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn access(&self, want: Access) -> Result<(), i64> {
        errno_result(fs_access_at(self.fd, &[], want, AtFlags::EMPTY_PATH))
    }
}

/// The secret the file `path` holds, at most `most` bytes, read for the caller
/// the kernel attests into a buffer erased when it drops. The file is judged
/// as it was opened ([`secret_file_admissible`]), so it cannot be swapped for
/// another between the check and the read.
///
/// # Errors
///
/// [`SecretFileRefusal`].
pub fn read_secret_file(path: &str, most: usize) -> Result<WipedBuf, SecretFileRefusal> {
    let uid = self_origin()
        .map_err(|raw| SecretFileRefusal::Unattested(Errno::from_syscall(raw)))?
        .uid();
    let io = |raw: i64| SecretFileRefusal::Io(Errno::from_syscall(raw));
    let file = File::open(path.as_bytes(), OpenFlags::READ).map_err(io)?;
    secret_file_admissible(&file.stat().map_err(io)?, uid)?;
    // One byte past the bound tells a file that fills it from one that
    // overruns it.
    let room = most.saturating_add(1);
    let out_of_memory = SecretFileRefusal::Io(Errno::OutOfMemory);
    let mut secret = WipedBuf::with_capacity(room).map_err(|_| out_of_memory)?;
    let slot = secret.extend_zeroed(room).ok_or(out_of_memory)?;
    let read = file.read_at(0, slot).map_err(io)?;
    if read > most {
        return Err(SecretFileRefusal::TooLong(most));
    }
    secret.truncate(read);
    Ok(secret)
}

impl Drop for File {
    fn drop(&mut self) {
        // Release the descriptor on the way out so a handle is never leaked.
        // A close failure has no continuation here (the handle is gone either
        // way), so the result is intentionally discarded.
        let _ = fs_close(self.fd);
    }
}

impl io::Read for File {
    /// Read from the **shared open-file-description cursor**, advancing it —
    /// the same sequential vocabulary every other descriptor speaks. Two
    /// handles cloned from one description (a spawn wire, a delegation)
    /// therefore walk the file together rather than each restarting it.
    ///
    /// Use [`File::read_at`] for a positional read that leaves the cursor
    /// alone.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Stream::new(self.fd).read(buf)
    }
}

impl io::Write for File {
    /// Write at the shared open-file-description cursor, advancing it (or at
    /// the end of file, for a handle opened with [`OpenFlags::APPEND`]).
    ///
    /// Use [`File::write_at`] for a positional write that leaves the cursor
    /// alone.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::Stream::new(self.fd).write(buf)
    }
}

/// A [`io::Read`] / [`io::Write`] view of a descriptor at an explicit,
/// self-advancing byte position.
///
/// This is what lets the positional helpers ([`File::read_at`],
/// [`File::write_at`], [`fs_read_full`], [`fs_write_all`]) reuse the one
/// fill/drain loop in [`io::Read`] / [`io::Write`] instead of carrying a
/// second copy of it: the loop calls back through the positional traps, and
/// the adapter — not the loop — keeps track of where the next chunk goes. It
/// never touches the descriptor's shared cursor.
struct PositionalIo {
    fd: u32,
    offset: u64,
}

impl PositionalIo {
    /// A view of `fd` starting at byte `offset`.
    const fn new(fd: u32, offset: u64) -> Self {
        Self { fd, offset }
    }

    /// Account `n` transferred bytes. Saturating: a position at the end of
    /// the 64-bit range stops advancing rather than wrapping onto the start
    /// of the file, and the caller's loop then makes no further progress and
    /// ends.
    fn advance(&mut self, n: usize) {
        self.offset = self.offset.saturating_add(n as u64);
    }
}

impl io::Read for PositionalIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = fs_read(self.fd, self.offset, buf).map_err(syscall_io_error)?;
        self.advance(n);
        Ok(n)
    }
}

impl io::Write for PositionalIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = fs_write(self.fd, self.offset, buf).map_err(syscall_io_error)?;
        self.advance(n);
        Ok(n)
    }
}

/// Wrap a raw negative kernel result (`-errno`) as the I/O layer's error.
fn syscall_io_error(ret: i64) -> io::Error {
    io::Error::Os(Errno::from_syscall(ret))
}

/// Unwrap an I/O-layer error back to the raw negative kernel result
/// (`-errno`) the positional [`File`] helpers report.
///
/// Only a kernel refusal can reach here — the positional adapter raises
/// nothing else and the fill/drain loops add no error of their own — so the
/// kernel's own code always survives the round trip.
fn positional_errno(err: io::Error) -> i64 {
    err.as_errno().to_syscall()
}

/// An open directory handle wrapping a [`File`] opened with
/// [`OpenFlags::DIRECTORY`]: the place its relative calls start from.
///
/// [`Dir::read`] reads one batch of packed [`tairix_abi::DirEntry`] records
/// into the caller's buffer, [`Dir::for_each_batch`] every batch in turn
/// through one, and [`Dir::read_all`] the whole listing. Its relative calls —
/// [`Dir::open_file`], [`Dir::unlink`], [`Dir::rename`] and the rest — resolve
/// a relative name from this directory, wherever it has been moved since it
/// was opened, and an absolute one as the free functions do; every one runs
/// as the caller. A directory redeemed from a [`tairix_abi::GRANT_SUBTREE`]
/// delegation is a capability instead: every call through it stays beneath
/// it, refusing an absolute name, and acts as its grantor.
#[derive(Debug)]
pub struct Dir {
    file: File,
}

/// The flags that make a directory and answer it open: exclusive, since a
/// directory already there is not the one made.
const NEW_DIRECTORY: OpenFlags = OpenFlags::CREATE
    .union(OpenFlags::DIRECTORY)
    .union(OpenFlags::EXCLUSIVE);

impl Dir {
    /// Open the directory at `path`, a relative `path` resolved from the
    /// working directory.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`.
    pub fn open(path: &[u8]) -> Result<Self, i64> {
        Self::from_open_result(fs_open_at(FD_CWD, path, OpenFlags::DIRECTORY, 0))
    }

    /// Make the directory at `path`, a relative `path` resolved from the
    /// working directory, born with `mode` less the process's [`umask`], and
    /// answer it open with no read or write access: what is done to it next
    /// reaches the directory made, whatever its name holds by then.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`:
    /// `-AlreadyExists` for a name already taken.
    pub fn create(path: &[u8], mode: u32) -> Result<Self, i64> {
        Self::from_open_result(fs_open_at(FD_CWD, path, NEW_DIRECTORY, mode))
    }

    /// Redeem the one-shot delegation `handle` of a directory capability
    /// minted to this task ([`fd_redeem`]): every path named from it stays
    /// beneath it and acts as its grantor.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fd_redeem` or the
    /// `fs_stat` after it; `-NotADirectory` for a delegation of anything but a
    /// directory, which is let go.
    pub fn from_delegation(handle: u64) -> Result<Self, i64> {
        Self::directory(File::from_delegation(handle)?)
    }

    /// [`from_delegation`](Self::from_delegation), redeeming only a handle
    /// `grantor` minted ([`fd_redeem_from`]), so no other process's
    /// delegation can stand in for the one expected.
    ///
    /// # Errors
    ///
    /// As [`from_delegation`](Self::from_delegation); `-NotFound` for a
    /// handle `grantor` did not mint to this task.
    pub fn from_delegation_by(handle: u64, grantor: ProcId) -> Result<Self, i64> {
        Self::directory(File::from_delegation_by(handle, grantor)?)
    }

    /// `file` as a directory, refused and let go where it is anything else.
    fn directory(file: File) -> Result<Self, i64> {
        if file.stat()?.kind != tairix_abi::FileKind::Directory {
            return Err(Errno::NotADirectory.to_syscall());
        }
        Ok(Self { file })
    }

    /// Wrap an open of a directory as an owned handle.
    fn from_open_result(ret: i64) -> Result<Self, i64> {
        File::from_open_result(ret).map(|file| Self { file })
    }

    /// This directory as the [`File`] it is held through, which reaches the
    /// directory's own node: its stat, mode, owner, attributes and access.
    #[must_use]
    pub fn as_file(&self) -> &File {
        &self.file
    }

    /// This directory as the [`File`] it is held through, owned: what a
    /// delegation of it is minted from.
    #[must_use]
    pub fn into_file(self) -> File {
        self.file
    }

    /// A second handle on this directory ([`fd_dup`]), each closing on its
    /// own drop.
    ///
    /// # Errors
    ///
    /// As [`File::duplicate`].
    pub fn duplicate(&self) -> Result<Self, i64> {
        self.file.duplicate().map(|file| Self { file })
    }

    /// Open the directory `name` names from here, never through a final
    /// link: a link there answers `-NotADirectory`.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`.
    pub fn open_dir(&self, name: &[u8]) -> Result<Self, i64> {
        Self::from_open_result(fs_open_at(
            self.fd(),
            name,
            OpenFlags::DIRECTORY.union(OpenFlags::NO_FOLLOW),
            0,
        ))
    }

    /// Open whatever `name` names from here with neither read nor write
    /// access — a handle its stat, its attributes and its access are asked
    /// through — through a final link only when `follow` asks it.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`.
    pub fn resolve(&self, name: &[u8], follow: bool) -> Result<File, i64> {
        let flags = if follow {
            OpenFlags::empty()
        } else {
            OpenFlags::NO_FOLLOW
        };
        File::from_open_result(fs_open_at(self.fd(), name, flags, 0))
    }

    /// Open the directory `name` names from here, through a final link as a
    /// path walk passes through one.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`.
    pub fn enter(&self, name: &[u8]) -> Result<Self, i64> {
        Self::from_open_result(fs_open_at(self.fd(), name, OpenFlags::DIRECTORY, 0))
    }

    /// Open what `name` names from here with `flags`, which open what exists:
    /// a node is created through [`Dir::create_file`], which names its mode.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`;
    /// `-OutOfRange` for `flags` that would create, refused before any call.
    pub fn open_file(&self, name: &[u8], flags: OpenFlags) -> Result<File, i64> {
        if flags.contains(OpenFlags::CREATE) {
            return Err(Errno::OutOfRange.to_syscall());
        }
        File::from_open_result(fs_open_at(self.fd(), name, flags, 0))
    }

    /// Open `name` from here with `flags`, creating it when it is absent: a
    /// new file is born with `mode` less the process's [`umask`], and an
    /// existing one keeps its own. A directory is made through
    /// [`Dir::make_dir`], which answers it as one.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the `fs_open`;
    /// `-OutOfRange` for `flags` naming a directory, refused before any call.
    pub fn create_file(&self, name: &[u8], flags: OpenFlags, mode: u32) -> Result<File, i64> {
        if flags.contains(OpenFlags::DIRECTORY) {
            return Err(Errno::OutOfRange.to_syscall());
        }
        File::from_open_result(fs_open_at(
            self.fd(),
            name,
            flags.union(OpenFlags::CREATE),
            mode,
        ))
    }

    /// [`Dir::create`] with a relative `name` made here.
    ///
    /// # Errors
    ///
    /// As [`Dir::create`].
    pub fn make_dir(&self, name: &[u8], mode: u32) -> Result<Self, i64> {
        Self::from_open_result(fs_open_at(self.fd(), name, NEW_DIRECTORY, mode))
    }

    /// [`fs_mkdir`] with a relative `name` made here.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn mkdir(&self, name: &[u8], mode: u32) -> Result<(), i64> {
        errno_result(fs_mkdir_at(self.fd(), name, mode))
    }

    /// [`fs_unlink`] of what `name` names from here, `expect` — required by
    /// an `EXPECT_*` flag, and only with one — checked under the volume's
    /// lock: a name no longer holding the node it describes is refused with
    /// `-Stale`, changing nothing.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn unlink(
        &self,
        name: &[u8],
        flags: UnlinkFlags,
        expect: Option<&NodeExpect>,
    ) -> Result<(), i64> {
        errno_result(fs_unlink_at(self.fd(), name, flags, expect))
    }

    /// [`fs_rename`] of what `from` names from here to `to` named from
    /// `to_dir`, `expect` describing the source as [`Dir::unlink`] reads it.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`); `-LengthOutOfRange` for a
    /// name too long to be one.
    pub fn rename(
        &self,
        from: &[u8],
        to_dir: &Self,
        to: &[u8],
        flags: RenameFlags,
        expect: Option<&NodeExpect>,
    ) -> Result<(), i64> {
        errno_result(fs_rename_at(
            self.fd(),
            from,
            to_dir.fd(),
            to,
            flags,
            expect,
        ))
    }

    /// [`fs_link`]: `new`, named from `new_dir`, as a second name for the node
    /// `existing` names from here.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`); `-LengthOutOfRange` for a
    /// name too long to be one.
    pub fn link(
        &self,
        existing: &[u8],
        new_dir: &Self,
        new: &[u8],
        flags: LinkFlags,
    ) -> Result<(), i64> {
        errno_result(fs_link_at(self.fd(), existing, new_dir.fd(), new, flags))
    }

    /// [`fs_symlink`]: the link `link`, made here, holding `target`.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn symlink(&self, target: &[u8], link: &[u8]) -> Result<(), i64> {
        errno_result(fs_symlink_at(target, self.fd(), link))
    }

    /// [`readlink`] of the link `name` names from here.
    ///
    /// # Errors
    ///
    /// As [`readlink`].
    pub fn readlink(&self, name: &[u8]) -> Result<alloc::string::String, Errno> {
        link_target(self.fd(), name)
    }

    /// [`fs_set_mode`] of what `name` names from here: [`AtFlags::NO_FOLLOW`]
    /// sets a final link's own bits, and [`AtFlags::EMPTY_PATH`] with an
    /// empty `name` this directory's.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn set_mode_at(&self, name: &[u8], mode: u32, flags: AtFlags) -> Result<(), i64> {
        errno_result(fs_set_mode_at(self.fd(), name, mode, flags))
    }

    /// [`fs_set_times`] of what `name` names from here, `flags` as
    /// [`Dir::set_mode_at`] reads them.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn set_times_at(
        &self,
        name: &[u8],
        change: &TimesChange,
        flags: AtFlags,
    ) -> Result<TimesKept, i64> {
        fs_set_times_at(self.fd(), name, change, flags)
    }

    /// [`fs_set_owner`] of what `name` names from here, `flags` as
    /// [`Dir::set_mode_at`] reads them.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn set_owner_at(&self, name: &[u8], uid: u32, gid: u32, flags: AtFlags) -> Result<(), i64> {
        errno_result(fs_set_owner_at(self.fd(), name, uid, gid, flags))
    }

    /// [`access`] of what `name` names from here, `flags` as
    /// [`Dir::set_mode_at`] reads them; with [`AtFlags::EMPTY_PATH`] the
    /// answer is under this descriptor's authority.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn access(&self, name: &[u8], want: Access, flags: AtFlags) -> Result<(), i64> {
        errno_result(fs_access_at(self.fd(), name, want, flags))
    }

    /// Make this directory the working directory, through
    /// [`AtFlags::EMPTY_PATH`]: the working directory follows it wherever it
    /// is moved.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`).
    pub fn chdir(&self) -> Result<(), i64> {
        errno_result(fs_chdir_at(self.fd(), &[], AtFlags::EMPTY_PATH))
    }

    /// The raw descriptor number this directory handle owns.
    #[must_use]
    pub fn fd(&self) -> u32 {
        self.file.fd()
    }

    /// Read the next batch of this directory's entries into `buf`, as
    /// [`fs_readdir`] does, `0` at the end.
    ///
    /// # Errors
    ///
    /// As [`fs_readdir`].
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, i64> {
        fs_readdir(self.file.fd(), buf, ReaddirFrom::Next)
    }

    /// Read the whole listing from its first entry, a batch at a time,
    /// sized to its exact byte length.
    ///
    /// # Errors
    ///
    /// The raw negative kernel result (`-errno`) of the failing
    /// `fs_readdir`, or `-OutOfMemory` when the listing cannot be held.
    pub fn read_all(&self) -> Result<alloc::vec::Vec<u8>, i64> {
        self.read_all_within(usize::MAX)
    }

    /// [`Self::read_all`], refused once the listing passes `max` bytes: the
    /// bound a reader of an untrusted tree sets so a hostile directory cannot
    /// make it hold more.
    ///
    /// # Errors
    ///
    /// As [`Self::read_all`], and `-LimitExceeded` past `max` bytes.
    pub fn read_all_within(&self, max: usize) -> Result<alloc::vec::Vec<u8>, i64> {
        read_batches(max, |buf, from| fs_readdir(self.file.fd(), buf, from))
    }

    /// Hand each batch of the listing, from its first entry, to `each`, every
    /// one read into `buf`, until `each` breaks or the listing ends: a listing
    /// walked without ever being held whole.
    ///
    /// # Errors
    ///
    /// As [`fs_readdir`], and `-OutOfRange` for a batch reported longer than
    /// `buf`.
    pub fn for_each_batch(
        &self,
        buf: &mut [u8],
        each: impl FnMut(&[u8]) -> core::ops::ControlFlow<()>,
    ) -> Result<(), i64> {
        stream_batches(buf, |buf, from| fs_readdir(self.file.fd(), buf, from), each)
    }

    /// Arm a change watch on this directory ([`fs_watch`]): add it to a
    /// wait-set as a [`tairix_abi::WaitSourceKind::DirWatch`] member and drain
    /// it with [`Self::read_changes`]. Arm before reading the listing, so no
    /// change falls between the two.
    ///
    /// # Errors
    ///
    /// As [`fs_watch`].
    pub fn watch(&self, latency_ns: u64) -> Result<(), i64> {
        fs_watch(self.file.fd(), latency_ns)
    }

    /// Drain one batch of this directory's recorded changes ([`fs_watch_read`]).
    ///
    /// # Errors
    ///
    /// As [`fs_watch_read`].
    pub fn read_changes(&self, buf: &mut [u8]) -> Result<usize, i64> {
        fs_watch_read(self.file.fd(), buf)
    }
}

/// Open the existing file at `path` for reading.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of [`File::open`].
pub fn open(path: &[u8]) -> Result<File, i64> {
    File::open(path, OpenFlags::READ)
}

/// Create (or truncate) the file at `path` for writing, a new one born with
/// `mode` less the process's [`umask`].
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of [`File::create`].
pub fn create(path: &[u8], mode: u32) -> Result<File, i64> {
    File::create(path, OpenFlags::WRITE.union(OpenFlags::TRUNCATE), mode)
}

/// Create the file at `path` for writing, born with `mode` less the process's
/// [`umask`], refusing any name already taken — a file, a directory, or a
/// link, which is never followed — rather than truncating or writing through
/// it.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of [`File::create`]:
/// `-AlreadyExists` when `path` is taken.
pub fn create_new(path: &[u8], mode: u32) -> Result<File, i64> {
    File::create(
        path,
        OpenFlags::WRITE
            .union(OpenFlags::EXCLUSIVE)
            .union(OpenFlags::NO_FOLLOW),
        mode,
    )
}

/// A whole listing read through `read`, a [`READDIR_BATCH_MAX`] batch at a
/// time from the start, into one buffer sized to its exact length, refused
/// once it passes `max` bytes.
///
/// A batch is filled until the next record does not fit, so one that leaves
/// room for the longest record ended the listing, and no further call is
/// spent learning so.
///
/// # Errors
///
/// The raw negative result of the failing `read`, `-OutOfRange` for a reader
/// reporting more bytes than it was handed, `-LimitExceeded` past `max`, or
/// `-OutOfMemory` when the listing cannot be held.
pub fn read_batches(
    max: usize,
    mut read: impl FnMut(&mut [u8], ReaddirFrom) -> Result<usize, i64>,
) -> Result<alloc::vec::Vec<u8>, i64> {
    let refusal = Errno::to_syscall;
    let mut out = alloc::vec::Vec::new();
    let mut from = ReaddirFrom::Start;
    loop {
        let held = out.len();
        out.try_reserve(READDIR_BATCH_MAX)
            .map_err(|_| refusal(Errno::OutOfMemory))?;
        out.resize(held + READDIR_BATCH_MAX, 0);
        let used = read(&mut out[held..], from)?;
        if used > READDIR_BATCH_MAX {
            return Err(refusal(Errno::OutOfRange));
        }
        out.truncate(held + used);
        if out.len() > max {
            return Err(refusal(Errno::LimitExceeded));
        }
        if ends_listing(used, READDIR_BATCH_MAX) {
            return Ok(out);
        }
        from = ReaddirFrom::Next;
    }
}

/// Each batch of a listing read through `read` into `buf`, from the start,
/// handed to `each` until it breaks or the listing ends, the end read as
/// [`read_batches`] reads it.
///
/// # Errors
///
/// The raw negative result of the failing `read`, or `-OutOfRange` for a
/// reader reporting more bytes than it was handed.
fn stream_batches(
    buf: &mut [u8],
    mut read: impl FnMut(&mut [u8], ReaddirFrom) -> Result<usize, i64>,
    mut each: impl FnMut(&[u8]) -> core::ops::ControlFlow<()>,
) -> Result<(), i64> {
    let mut from = ReaddirFrom::Start;
    loop {
        let used = read(buf, from)?;
        let batch = buf.get(..used).ok_or(Errno::OutOfRange.to_syscall())?;
        if each(batch).is_break() || ends_listing(used, buf.len()) {
            return Ok(());
        }
        from = ReaddirFrom::Next;
    }
}

/// Whether a batch of `used` bytes read into `room` ended its listing: a batch
/// is filled until the next record does not fit, so one leaving room for the
/// longest record had none left to give, and an empty one is the end.
const fn ends_listing(used: usize, room: usize) -> bool {
    used == 0 || used.saturating_add(tairix_abi::DirEntry::MAX_LEN) <= room
}

/// Read the whole directory listing at `path`, returning the packed
/// [`tairix_abi::DirEntry`] stream sized to its exact byte length — walk it
/// with [`tairix_abi::fs::DirEntries`].
///
/// The one directory-listing call every tool shares (`ls`, the filesystem
/// browser): a [`Dir::open`] resolve-and-authorise, then [`Dir::read_all`]'s
/// batch loop, so no consumer re-derives it.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of the failing `fs_open` or
/// `fs_readdir` syscall.
pub fn read_dir_all(path: &[u8]) -> Result<alloc::vec::Vec<u8>, i64> {
    Dir::open(path)?.read_all()
}

/// The least a whole-file read grows by while the file runs past the size its
/// descriptor stated, or states none, and where it starts when the stated size
/// cannot be reserved.
///
/// Growth past the stated size is the unusual case — a file changing under the
/// read — and doubles from here, so a long file costs few reallocations: a
/// stated size is read in [`tairix_abi::fs::FS_IO_MAX`] pieces.
const FILE_STREAM_CHUNK: usize = 64 * 1024;

// A growth step must be transferable by one syscall, and non-empty, or the
// read below could not make progress.
const _: () = assert!(FILE_STREAM_CHUNK > 0 && FILE_STREAM_CHUNK <= tairix_abi::fs::FS_IO_MAX);

/// Read the open descriptor `fd` from its start until end-of-file, answering at
/// most one byte past `cap`.
///
/// The one whole-file policy every consumer shares. The size the descriptor
/// states reserves the answer once and every read lands straight in it, as
/// large as one syscall moves ([`tairix_abi::fs::FS_IO_MAX`]), so a document of
/// megabytes costs a handful of traps and no copy beyond the kernel's own. The
/// size is only a hint — a file can change under the read — so the read still
/// ends on end-of-file. Answering *past* the cap rather than truncating at it
/// is what lets a caller tell an oversize document from one that exactly fits:
/// a length above `cap` is the whole-document refusal to state, never a
/// silently shortened answer the caller would go on to parse.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of the failing `fs_read`, or
/// `-OutOfMemory` when the answer cannot be reserved.
pub fn read_fd_to_end(fd: u32, cap: usize) -> Result<alloc::vec::Vec<u8>, i64> {
    let stated = stat_fd(fd).ok().map(|stat| stat.size);
    read_to_end_from(stated, cap, |offset, buf| fs_read(fd, offset, buf))
}

/// Open `path` read-only under the caller's own identity and read it whole
/// with [`read_fd_to_end`], answering at most one byte past `cap`. The
/// descriptor is closed whatever the read answered.
///
/// # Errors
///
/// The raw negative kernel result (`-errno`) of the open or of the read.
pub fn read_path_to_end(path: &[u8], cap: usize) -> Result<alloc::vec::Vec<u8>, i64> {
    let file = File::open(path, tairix_abi::fs::OpenFlags::READ)?;
    read_fd_to_end(file.fd(), cap)
}

/// Read the text document at `path` whole under the caller's own identity:
/// `None` where nothing is there.
///
/// # Errors
///
/// The open's or the read's refusal; [`tairix_abi::Errno::LengthOutOfRange`]
/// for a document past `cap` bytes, and [`tairix_abi::Errno::OutOfRange`]
/// for one that is not UTF-8. A parser bounded at `cap` is handed the whole
/// document or nothing, never a prefix.
pub fn read_document(
    path: &[u8],
    cap: usize,
) -> Result<Option<alloc::string::String>, tairix_abi::Errno> {
    document_of(read_path_to_end(path, cap), cap)
}

/// [`read_document`]'s answer to what reading the file answered.
fn document_of(
    read: Result<alloc::vec::Vec<u8>, i64>,
    cap: usize,
) -> Result<Option<alloc::string::String>, tairix_abi::Errno> {
    use tairix_abi::Errno;

    let bytes = match read {
        Ok(bytes) => bytes,
        Err(raw) => {
            return match Errno::from_syscall(raw) {
                Errno::NotFound => Ok(None),
                err => Err(err),
            };
        }
    };
    if bytes.len() > cap {
        return Err(Errno::LengthOutOfRange);
    }
    alloc::string::String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Errno::OutOfRange)
}

/// [`read_fd_to_end`]'s policy over the positional reader `read` of a file
/// whose descriptor stated its size as `stated`.
fn read_to_end_from(
    stated: Option<u64>,
    cap: usize,
    mut read: impl FnMut(u64, &mut [u8]) -> Result<usize, i64>,
) -> Result<alloc::vec::Vec<u8>, i64> {
    let limit = cap.saturating_add(1);
    // The stated size plus the one byte whose absence proves end-of-file. Only
    // a hint, so one that cannot be reserved starts small rather than failing.
    let first = stated
        .map_or(FILE_STREAM_CHUNK, |size| {
            usize::try_from(size).map_or(usize::MAX, |size| size.saturating_add(1))
        })
        .min(limit);
    let mut bytes = alloc::vec::Vec::new();
    if bytes.try_reserve_exact(first).is_err() {
        bytes
            .try_reserve_exact(FILE_STREAM_CHUNK.min(limit))
            .map_err(|_| out_of_memory())?;
    }
    // The buffer's length is how far it is zeroed and `filled` how far it is
    // read, so each byte is zeroed once however short the reads.
    let mut filled = 0;
    while filled < limit {
        if filled == bytes.len() {
            if bytes.len() == bytes.capacity() {
                let step = bytes.capacity().max(FILE_STREAM_CHUNK).min(limit - filled);
                bytes.try_reserve_exact(step).map_err(|_| out_of_memory())?;
            }
            let room = bytes
                .capacity()
                .min(limit)
                .min(filled.saturating_add(tairix_abi::fs::FS_IO_MAX));
            bytes.resize(room, 0);
        }
        let end = bytes
            .len()
            .min(filled.saturating_add(tairix_abi::fs::FS_IO_MAX));
        let offset = u64::try_from(filled).unwrap_or(u64::MAX);
        let taken = read(offset, &mut bytes[filled..end])?;
        if taken > end - filled {
            return Err(tairix_abi::Errno::OutOfRange.to_syscall());
        }
        if taken == 0 {
            break;
        }
        filled += taken;
    }
    bytes.truncate(filled);
    Ok(bytes)
}

/// The `-errno` a refused allocation surfaces as.
fn out_of_memory() -> i64 {
    tairix_abi::Errno::OutOfMemory.to_syscall()
}

/// Define the program's entry point.
///
/// `$entry` must be a `fn() -> i32`; the macro exports the runtime's
/// `__tairix_rt_main` symbol (which `_start` calls) so it invokes `$entry` and
/// hands its return value to the runtime, which routes it through `exit`.
/// Invoke it exactly once, at the crate root of a `#![no_main]` program.
#[macro_export]
macro_rules! entry {
    ($entry:path) => {
        // `#[no_mangle]` exports the fixed symbol `_start` resolves; the item
        // is private (no `pub`) so it needs no rustdoc and exports nothing to
        // the program's own namespace beyond the symbol the runtime links.
        #[no_mangle]
        fn __tairix_rt_main() -> i32 {
            // Bind through a `fn() -> i32` so a mis-typed entry is a clear
            // compile error here rather than a link-time mismatch.
            let entry: fn() -> i32 = $entry;
            entry()
        }
    };
}

#[cfg(test)]
mod tests {
    /// Open under `refusal` for a read-write ask the caller may make, as
    /// `may_write` says, recording each ask's flags.
    fn preferring_write(
        (write, may_write): (bool, bool),
        refusal: Option<Errno>,
    ) -> (Result<bool, Errno>, alloc::vec::Vec<OpenFlags>) {
        let mut asked = alloc::vec::Vec::new();
        let opened = super::writable_else_readable(
            write,
            || may_write,
            |flags| {
                asked.push(flags);
                match refusal {
                    Some(err) if flags.contains(OpenFlags::WRITE) => Err(err),
                    _ => Ok(()),
                }
            },
        );
        (opened.map(|((), writable)| writable), asked)
    }

    #[test]
    fn a_file_is_opened_read_write_where_the_caller_may_write_it() {
        let (writable, asked) = preferring_write((true, true), None);
        assert_eq!(writable, Ok(true));
        assert_eq!(asked, [OpenFlags::READ.union(OpenFlags::WRITE)]);
    }

    /// Regression: a file the caller may only read, and one on a read-only
    /// volume — every picture `/System` ships — are opened to read without
    /// first asking to write, which the kernel refused and audited as a
    /// rejection.
    #[test]
    fn a_file_the_caller_may_not_write_is_opened_read_only_unasked() {
        let (writable, asked) = preferring_write((true, false), None);
        assert_eq!(writable, Ok(false));
        assert_eq!(asked, [OpenFlags::READ]);
    }

    /// One the caller lost the right to write since it asked is still opened
    /// to read.
    #[test]
    fn a_write_refused_after_all_still_opens_the_file_read_only() {
        for refusal in [Errno::PermissionDenied, Errno::ReadOnly] {
            let (writable, asked) = preferring_write((true, true), Some(refusal));
            assert_eq!(writable, Ok(false), "{refusal:?}");
            assert_eq!(
                asked,
                [OpenFlags::READ.union(OpenFlags::WRITE), OpenFlags::READ]
            );
        }
    }

    #[test]
    fn any_other_refusal_ends_the_open_and_a_reader_never_asks_to_write() {
        let (writable, asked) = preferring_write((true, true), Some(Errno::NotFound));
        assert_eq!(writable, Err(Errno::NotFound));
        assert_eq!(asked.len(), 1, "no read-only retry for a missing file");
        let (writable, asked) = preferring_write((false, true), Some(Errno::PermissionDenied));
        assert_eq!(writable, Ok(false));
        assert_eq!(asked, [OpenFlags::READ]);
    }

    use super::*;
    // The trap seam lives in `tairix-abi-trap` (the single trap home) and is reached here through the `host-seam`
    // dev-dependency feature; production builds never compile it.
    use tairix_abi::elevate::ELEVATE_MAX_REPLY;
    use tairix_abi::secret::Secret;
    use tairix_abi_trap::seam;
    use tairix_abi_trap::seam::{capture, refusal};

    #[test]
    fn the_runtimes_events_are_distinct_and_inside_its_own_range() {
        let ids = [PANIC_REPORTED.0, OUT_OF_MEMORY_REPORTED.0];
        assert!(ids
            .iter()
            .all(|id| (RT_RANGE_START..RT_RANGE_END).contains(id)));
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn a_call_withdrawn_after_its_readiness_is_nothing_to_serve_and_never_parks() {
        let mut request = [0u8; 16];
        let (number, args) = capture(refusal(Errno::WouldBlock), || {
            assert_eq!(call_recv_ready(3, &mut request), Ok(None));
        });
        assert_eq!(number, NUM_CALL_RECV);
        assert_eq!(args[0], 3);
        assert_eq!(
            args[4],
            u64::from(tairix_abi::CallRecvFlags::NON_BLOCKING.bits()),
            "a take after readiness must not park"
        );
    }

    #[test]
    fn a_ready_call_is_taken_and_any_other_refusal_surfaces() {
        let mut request = [0u8; 16];
        seam::arm(12);
        assert_eq!(
            call_recv_ready(3, &mut request),
            Ok(Some(ServedCall { ticket: 0, len: 12 }))
        );
        for refused in [
            Errno::NotFound,
            Errno::PermissionDenied,
            Errno::BufferTooSmall,
        ] {
            seam::arm(refusal(refused));
            assert_eq!(call_recv_ready(3, &mut request), Err(refused));
        }
    }

    #[test]
    fn a_refused_peer_origin_names_no_one() {
        let (number, args) = capture(refusal(Errno::NotFound), || {
            assert_eq!(peer_origin(4, 9).map(|_| ()), Err(Errno::NotFound));
        });
        assert_eq!(number, NUM_CALL_PEER_ORIGIN);
        assert_eq!((args[0], args[1]), (4, 9));
        assert_eq!(
            args[3],
            u64::try_from(ORIGIN_WIRE_LEN).expect("fits"),
            "room for one whole record"
        );
    }

    #[test]
    fn code_install_asks_by_both_whole_pids_and_answers_the_target_address() {
        let (number, args) = capture(0x4_0000_0000, || {
            assert_eq!(code_install(12, -1, 0xC000_0000, 4096), Ok(0x4_0000_0000));
        });
        assert_eq!(number, NUM_CODE_INSTALL);
        assert_eq!(args[0], 12);
        assert_eq!(
            args[1],
            (-1i64).cast_unsigned(),
            "a pid is the whole register"
        );
        assert_eq!((args[2], args[3]), (0xC000_0000, 4096));
        assert_eq!(&args[4..], &[0, 0]);
        seam::arm(refusal(Errno::PermissionDenied));
        assert_eq!(
            code_install(12, 13, 0xC000_0000, 4096),
            Err(Errno::PermissionDenied)
        );
    }

    #[test]
    fn a_child_origin_asks_by_the_whole_pid_and_a_short_record_names_no_one() {
        let (number, args) = capture(refusal(Errno::NotFound), || {
            assert_eq!(child_origin(-7).map(|_| ()), Err(Errno::NotFound));
        });
        assert_eq!(number, NUM_CHILD_ORIGIN);
        assert_eq!(
            args[0],
            (-7i64).cast_unsigned(),
            "the pid is the whole register"
        );
        assert_eq!(
            args[2],
            u64::try_from(ORIGIN_WIRE_LEN).expect("fits"),
            "room for one whole record"
        );
        assert_eq!(&args[3..], &[0, 0, 0]);
        seam::arm(5);
        assert_eq!(child_origin(9).map(|_| ()), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn reading_full_carries_on_past_short_reads_and_stops_at_the_end() {
        let mut into = [0u8; 3];
        seam::arm(1);
        assert_eq!(fs_read_full(5, 20, &mut into), Ok(3));
        let (number, args) = seam::last_call().expect("a trap");
        assert_eq!(number, NUM_FS_READ);
        assert_eq!(
            (args[0], args[1], args[3]),
            (5, 22, 1),
            "the last byte is asked for alone, at its own offset"
        );
        seam::arm(0);
        assert_eq!(fs_read_full(5, 0, &mut into), Ok(0), "the file has ended");
        seam::arm(refusal(Errno::PermissionDenied));
        assert_eq!(fs_read_full(5, 0, &mut into), Err(Errno::PermissionDenied));
    }

    #[test]
    fn writing_everything_carries_on_past_short_writes_and_refuses_one_that_takes_nothing() {
        seam::arm(1);
        assert_eq!(fs_write_all(7, 10, b"abc"), Ok(()));
        let (number, args) = seam::last_call().expect("a trap");
        assert_eq!(number, NUM_FS_WRITE);
        assert_eq!(
            (args[0], args[1], args[3]),
            (7, 12, 1),
            "the last byte is written alone, at its own offset"
        );

        seam::arm(0);
        assert_eq!(
            fs_write_all(7, 0, b"abc"),
            Err(Errno::DeviceFault),
            "a write that takes nothing is refused, not asked again"
        );
        seam::arm(refusal(Errno::NoSpace));
        assert_eq!(fs_write_all(7, 0, b"abc"), Err(Errno::NoSpace));
    }

    #[test]
    fn the_attribute_key_walk_marshals_the_descriptor_and_index_and_ends_on_zero() {
        // A node with no visible attributes: the first call answers
        // end-of-list, which is what ends the walk.
        let file = File { fd: 6 };
        seam::arm(0);
        let keys = file.attr_keys().expect("an empty set is an answer");
        assert!(keys.is_empty());
        let (number, args) = seam::last_call().expect("exactly one trap");
        assert_eq!(number, NUM_FS_ATTR_LIST);
        assert_eq!(args[0], 6, "the descriptor asked about");
        assert_eq!(args[1], 0, "the first index asked for");
        assert_eq!(
            args[3],
            u64::try_from(tairix_abi::FS_ATTR_KEY_MAX).expect("fits"),
            "a buffer the longest key always fits"
        );
        core::mem::forget(file);
    }

    #[test]
    fn a_volume_without_attribute_storage_refuses_the_walk_rather_than_answering_empty() {
        // `NotSupported` is a different fact from "this node has none", and a
        // caller states it rather than showing an empty set.
        let file = File { fd: 6 };
        seam::arm(refusal(Errno::NotSupported));
        assert_eq!(file.attr_keys(), Err(Errno::NotSupported.to_syscall()));
        seam::arm(refusal(Errno::PermissionDenied));
        assert_eq!(file.attr_keys(), Err(Errno::PermissionDenied.to_syscall()));
        core::mem::forget(file);
    }

    #[test]
    fn an_attribute_value_read_marshals_the_descriptor_and_key_and_is_sized_to_the_answer() {
        let file = File { fd: 6 };
        seam::arm(3);
        let value = file.attr_value(b"user.k").expect("a value");
        assert_eq!(value.len(), 3, "sized to what the kernel reported");
        let (number, args) = seam::last_call().expect("exactly one trap");
        assert_eq!(number, NUM_FS_ATTR_GET);
        assert_eq!(args[0], 6, "the descriptor asked about");
        assert_eq!(args[2], 6, "the key's length");
        assert_eq!(
            args[4],
            u64::try_from(tairix_abi::FS_ATTR_VALUE_MAX).expect("fits"),
            "a buffer the largest stored value always fits"
        );

        // An empty value is a legitimate answer, not an absent attribute.
        seam::arm(0);
        assert_eq!(file.attr_value(b"user.k"), Ok(alloc::vec::Vec::new()));

        // A backing that reports more bytes than it was handed room for is
        // refused rather than trusted.
        seam::arm(u64::try_from(tairix_abi::FS_ATTR_VALUE_MAX + 1).expect("fits"));
        assert_eq!(
            file.attr_value(b"user.k"),
            Err(Errno::OutOfRange.to_syscall())
        );

        // And a refusal surfaces unchanged: no such attribute is an answer.
        seam::arm(refusal(Errno::NoData));
        assert_eq!(file.attr_value(b"user.k"), Err(Errno::NoData.to_syscall()));
        core::mem::forget(file);
    }

    #[test]
    fn a_record_within_the_field_bound_marshals_every_field() {
        let fields = [
            tairix_log::Field {
                key: "x_off_bits",
                value: tairix_abi::FieldValue::UnsignedInt(8),
            },
            tairix_log::Field {
                key: "y_off_bits",
                value: tairix_abi::FieldValue::UnsignedInt(24),
            },
        ];
        let event = tairix_log::Event {
            level: tairix_log::Level::Info,
            id: tairix_log::EventId(4150),
            message: "hid layout",
            fields: &fields,
        };
        let mut pairs = [("", tairix_abi::FieldValue::Null); tairix_abi::LOG_FIELDS_MAX];
        assert_eq!(marshal_log_fields(&event, &mut pairs), 2);
        assert_eq!(pairs[0].0, "x_off_bits");
        assert_eq!(pairs[1].0, "y_off_bits");
    }

    #[test]
    fn a_record_over_the_field_bound_states_its_shortfall() {
        // The silent shed is what cost a diagnosis: the reader saw a
        // complete-looking line whose most useful fields had been dropped.
        const OVER: usize = tairix_abi::LOG_FIELDS_MAX + 3;
        let fields = [tairix_log::Field {
            key: "k",
            value: tairix_abi::FieldValue::UnsignedInt(1),
        }; OVER];
        let event = tairix_log::Event {
            level: tairix_log::Level::Info,
            id: tairix_log::EventId(1),
            message: "wide",
            fields: &fields,
        };
        let mut pairs = [("", tairix_abi::FieldValue::Null); tairix_abi::LOG_FIELDS_MAX];
        let count = marshal_log_fields(&event, &mut pairs);
        assert_eq!(count, tairix_abi::LOG_FIELDS_MAX);
        let (key, value) = pairs[count - 1];
        assert_eq!(key, "fields_dropped");
        // Four: the three past the bound, plus the one whose slot the marker
        // took.
        assert_eq!(value, tairix_abi::FieldValue::UnsignedInt(4));
    }

    #[test]
    fn stream_write_marshals_fd_pointer_and_len() {
        let buffer = *b"hello\n";
        let (number, args) = capture(6, || {
            assert_eq!(stream_write_result(tairix_abi::STDOUT, &buffer), Ok(6));
        });
        assert_eq!(number, NUM_STREAM_WRITE);
        assert_eq!(args[0], u64::from(tairix_abi::STDOUT));
        assert_eq!(args[1], buffer.as_ptr() as usize as u64);
        assert_eq!(args[2], 6);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn stream_write_marshals_whichever_descriptor_it_is_given() {
        let buffer = *b"warn\n";
        let (number, args) = capture(5, || {
            assert_eq!(stream_write_result(tairix_abi::STDERR, &buffer), Ok(5));
        });
        assert_eq!(number, NUM_STREAM_WRITE);
        assert_eq!(args[0], u64::from(tairix_abi::STDERR));
        // An ordinary descriptor takes the identical path: one vocabulary.
        let (number, args) = capture(5, || {
            assert_eq!(stream_write_result(7, &buffer), Ok(5));
        });
        assert_eq!(number, NUM_STREAM_WRITE);
        assert_eq!(args[0], 7);
    }

    #[test]
    fn stream_write_surfaces_the_kernel_refusal_rather_than_a_zero_count() {
        // A refused write (missing `CAP_CONSOLE_WRITE`, a read-only
        // descriptor, a broken pipe) must reach the caller as its own code:
        // reporting `0` would make the failure indistinguishable from a sink
        // that merely accepted nothing, and `write_all` would report the
        // wrong reason.
        let buffer = [0u8; 16];
        let (_, _) = capture(refusal(Errno::PermissionDenied), || {
            assert_eq!(
                stream_write_result(tairix_abi::STDOUT, &buffer),
                Err(Errno::PermissionDenied)
            );
        });
        let (_, _) = capture(refusal(Errno::BrokenPipe), || {
            assert_eq!(stream_write_result(9, &buffer), Err(Errno::BrokenPipe));
        });
    }

    #[test]
    fn stream_read_surfaces_the_kernel_refusal_rather_than_end_of_input() {
        // The defect this replaces: a failure reported as `Ok(0)` reads as
        // clean end-of-input, so a consumer silently truncates its input.
        let mut buffer = [0u8; 16];
        let (number, args) = capture(refusal(Errno::NotFound), || {
            assert_eq!(stream_read_result(4, &mut buffer, 0), Err(Errno::NotFound));
        });
        assert_eq!(number, NUM_STREAM_READ);
        assert_eq!(args[0], 4);
        // A genuine end-of-input is still an honest zero-length read.
        let (_, _) = capture(0, || {
            assert_eq!(stream_read_result(4, &mut buffer, 0), Ok(0));
        });
    }

    #[test]
    fn stream_read_marshals_its_timeout_bound() {
        let mut buffer = [0u8; 8];
        let (number, args) = capture(3, || {
            assert_eq!(stream_read_result(0, &mut buffer, 250), Ok(3));
        });
        assert_eq!(number, NUM_STREAM_READ);
        assert_eq!(args[3], 250);
    }

    #[test]
    fn stream_transfers_clamp_an_oversized_count_to_the_buffer_length() {
        // Defence in depth: a count larger than the buffer (a buggy kernel)
        // is clamped so the caller can never index past the slice it owns.
        let buffer = [0u8; 4];
        let (_, _) = capture(93, || {
            assert_eq!(stream_write_result(tairix_abi::STDOUT, &buffer), Ok(4));
        });
        let mut inbound = [0u8; 4];
        let (_, _) = capture(93, || {
            assert_eq!(
                stream_read_result(tairix_abi::STDIN, &mut inbound, 0),
                Ok(4)
            );
        });
    }

    #[test]
    fn volume_transfers_marshal_the_volume_block_and_buffer() {
        let mut inbound = [0u8; 512];
        let (number, args) = capture(0, || {
            assert_eq!(volume_read(9, 40, &mut inbound), Ok(()));
        });
        assert_eq!(number, NUM_VOLUME_READ);
        assert_eq!(args, [9, 40, inbound.as_ptr() as usize as u64, 512, 0, 0]);
        let outbound = [7u8; 1024];
        let (number, args) = capture(refusal(Errno::ReadOnly), || {
            assert_eq!(volume_write(9, 41, &outbound), Err(Errno::ReadOnly));
        });
        assert_eq!(number, NUM_VOLUME_WRITE);
        assert_eq!(args, [9, 41, outbound.as_ptr() as usize as u64, 1024, 0, 0]);
    }

    #[test]
    fn archive_transfers_marshal_the_region_and_offset_and_count_no_further_than_the_buffer() {
        let mut inbound = [0u8; 100];
        let (number, args) = capture(60, || {
            assert_eq!(archive_read(9, 0, 1 << 40, &mut inbound), Ok(60));
        });
        assert_eq!(number, NUM_ARCHIVE_READ);
        assert_eq!(
            args,
            [9, 0, 1 << 40, inbound.as_ptr() as usize as u64, 100, 0]
        );
        let (_, _) = capture(101, || {
            assert_eq!(archive_read(9, 0, 0, &mut inbound), Ok(100));
        });
        let outbound = [7u8; 33];
        let (number, args) = capture(refusal(Errno::ReadOnly), || {
            assert_eq!(archive_write(9, 2, 5, &outbound), Err(Errno::ReadOnly));
        });
        assert_eq!(number, NUM_ARCHIVE_WRITE);
        assert_eq!(args, [9, 2, 5, outbound.as_ptr() as usize as u64, 33, 0]);
    }

    #[test]
    fn volume_ctl_marshals_both_buffers_and_never_counts_past_its_reply() {
        use tairix_abi::volume::{VolumeCtl, VOLUME_CTL_LEN, VOLUME_INFO_LEN};
        let ctl = VolumeCtl::Info;
        let mut reply = [0u8; VOLUME_INFO_LEN];
        let (number, args) = capture(VOLUME_INFO_LEN as u64, || {
            assert_eq!(volume_ctl(3, &ctl, &mut reply), Ok(VOLUME_INFO_LEN));
        });
        assert_eq!(number, NUM_VOLUME_CTL);
        assert_eq!(args[0], 3);
        assert_ne!(args[1], 0, "the encoded request");
        assert_eq!(args[2], VOLUME_CTL_LEN as u64);
        assert_eq!(
            args[3..],
            [reply.as_ptr() as usize as u64, VOLUME_INFO_LEN as u64, 0]
        );
        let (_, _) = capture(VOLUME_INFO_LEN as u64 + 9, || {
            assert_eq!(volume_ctl(3, &ctl, &mut reply), Ok(VOLUME_INFO_LEN));
        });
    }

    #[test]
    fn volume_serve_answers_a_refusal_with_none_and_maps_no_grant_it_cannot_trust() {
        use tairix_abi::driver::filesystem::{NameMatching, NodeId, NodeIdentity};
        use tairix_abi::fsserve::{ServeFrame, ServeOffer, SERVE_FRAME_LEN, SERVE_GRANT_LEN};
        let refuse = ServeFrame::Refuse(tairix_abi::DriverError::BadMagic);
        let (number, args) = capture(0, || {
            assert!(matches!(volume_serve(5, &refuse), Ok(None)));
        });
        assert_eq!(number, NUM_VOLUME_SERVE);
        assert_eq!(args[0], 5);
        assert_eq!(args[2], SERVE_FRAME_LEN as u64);
        assert_eq!(args[4], SERVE_GRANT_LEN as u64);
        let serve = ServeFrame::Serve(ServeOffer {
            root: NodeId::from_raw(1),
            name_matching: NameMatching::Exact,
            node_identity: NodeIdentity::Stable,
            attrs: false,
            title: false,
            title_apart: false,
            write_refusal: None,
            format: tairix_abi::volume::FormatName::Ext4,
        });
        // A grant answered short of whole, or whole but never written, is
        // refused before any window is built over it.
        for answered in [16, SERVE_GRANT_LEN as u64] {
            let (_, _) = capture(answered, || {
                assert_eq!(volume_serve(5, &serve).err(), Some(Errno::LengthOutOfRange));
            });
        }
    }

    #[test]
    fn network_attachments_marshal_their_frames_and_refuse_a_grant_they_cannot_trust() {
        use tairix_abi::driver::filesystem::{NameMatching, NodeId, NodeIdentity};
        use tairix_abi::fsserve::{Lanes, ServeOffer};
        use tairix_abi::netattach::{
            FsserveCtl, NetworkAttach, NetworkOffer, OfferId, Presentation, ATTACH_HEAD_LEN,
            ATTACH_OUTCOME_LEN, OFFER_GRANT_LEN,
        };
        let offer = NetworkOffer {
            serve: ServeOffer {
                root: NodeId::from_raw(1),
                name_matching: NameMatching::AsciiCaseInsensitive,
                node_identity: NodeIdentity::Stable,
                attrs: false,
                title: false,
                title_apart: false,
                write_refusal: None,
                format: tairix_abi::volume::FormatName::Smb3,
            },
            for_uid: 1000,
            for_process: tairix_abi::ProcId::from_raw([3; 16]),
            key: [7; 16],
            lanes: Lanes::new(4, 64 * 1024).expect("lanes"),
            source: "//nas/share",
            label: "share",
        };
        // A grant the kernel never wrote is refused before any window is
        // built over it.
        let (number, args) = capture(OFFER_GRANT_LEN as u64, || {
            assert_eq!(fsserve_offer(&offer).err(), Some(Errno::LengthOutOfRange));
        });
        assert_eq!(number, NUM_FSSERVE_OFFER);
        assert_eq!(
            args[1],
            60 + 11 + 5,
            "the source and the label follow the head"
        );
        assert_eq!(args[3], OFFER_GRANT_LEN as u64);
        let attach = NetworkAttach {
            name: Some("share"),
            presentation: Presentation::Private,
            read_only: false,
            target: None,
        };
        let id = OfferId::new(9).expect("an offer");
        // An outcome the kernel never wrote is no outcome at all.
        let (number, args) = capture(ATTACH_OUTCOME_LEN as u64, || {
            assert_eq!(fsserve_attach(id, &attach).err(), Some(Errno::OutOfRange));
        });
        assert_eq!(number, NUM_FSSERVE_ATTACH);
        let frame = ATTACH_HEAD_LEN + "share".len();
        assert_eq!(
            (args[0], args[2], args[4]),
            (9, frame as u64, ATTACH_OUTCOME_LEN as u64)
        );
        let (_, args) = capture(ATTACH_OUTCOME_LEN as u64, || {
            let unnamed = NetworkAttach {
                name: None,
                ..attach
            };
            let _ = fsserve_attach(id, &unnamed);
        });
        assert_eq!(args[2], ATTACH_HEAD_LEN as u64, "no name, no name bytes");
        // Each op travels as the one encoding the ABI defines for it.
        let unreachable = FsserveCtl::Standing(tairix_abi::netattach::Standing::Unreachable);
        for op in [FsserveCtl::Abandon, FsserveCtl::Withdraw, unreachable] {
            let (number, args) = capture(0, || assert_eq!(fsserve_ctl(id, op), Ok(())));
            assert_eq!(number, NUM_FSSERVE_CTL);
            assert_eq!(&args[..2], &[9, u64::from(op.as_u32())], "{op:?}");
        }
        assert_ne!(
            unreachable.as_u32(),
            FsserveCtl::Withdraw.as_u32(),
            "a standing travels as its own op"
        );
        let (number, args) = capture(0, || assert_eq!(view_unbind("/Storage/x"), Ok(())));
        assert_eq!(number, NUM_VIEW_UNBIND);
        assert_eq!(args[1], 10);
        let image = tairix_abi::imageattach::ImageAttach {
            name: None,
            presentation: Presentation::Private,
            access: tairix_abi::imageattach::ImageAccess::ReadOnly,
            target: None,
            expects: None,
            adopt: false,
            file_name: None,
        };
        let (number, args) = capture(ATTACH_OUTCOME_LEN as u64, || {
            assert_eq!(image_attach(5, &image, None).err(), Some(Errno::OutOfRange));
        });
        assert_eq!(number, NUM_IMAGE_ATTACH);
        assert_eq!(
            (args[0], args[2], args[4]),
            (5, ATTACH_HEAD_LEN as u64, ATTACH_OUTCOME_LEN as u64)
        );
    }

    #[test]
    fn a_serve_answer_is_read_only_as_far_as_the_kernel_wrote_it() {
        use tairix_abi::fsserve::{ServeGrant, FSSERVE_WINDOW_LEN};
        let grant = ServeGrant {
            endpoint: 7,
            window: 0,
            window_len: u32::try_from(FSSERVE_WINDOW_LEN).expect("a window length"),
        }
        .encode();
        assert!(matches!(served_grant(&grant, 0), Ok(None)));
        // Twenty bytes already carry the window length; read with the
        // unwritten pad as though whole, they would pass for a grant.
        assert_eq!(
            served_grant(&grant, 20).err(),
            Some(Errno::LengthOutOfRange)
        );
        assert_eq!(
            served_grant(&grant, grant.len()).err(),
            Some(Errno::OutOfRange),
            "a grant naming no window maps none"
        );
        assert_eq!(
            served_grant(&grant, grant.len() + 1).err(),
            Some(Errno::OutOfRange),
            "an answer past the grant"
        );
    }

    #[test]
    fn ipc_send_marshals_endpoint_pointer_and_len() {
        let payload = *b"reply-record";
        let (number, args) = capture(0, || {
            assert_eq!(ipc_send(42, &payload), Ok(()));
        });
        assert_eq!(number, NUM_IPC_SEND);
        assert_eq!(args[0], 42);
        assert_eq!(args[1], payload.as_ptr() as usize as u64);
        assert_eq!(args[2], payload.len() as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn ipc_send_surfaces_the_kernels_refusal() {
        // `NotFound` (unbound endpoint) arrives as the two's-complement
        // negation, read back as itself.
        let payload = [0u8; 4];
        let raw = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(raw.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(ipc_send(7, &payload), Err(tairix_abi::Errno::NotFound));
        });
    }

    #[test]
    fn the_elevation_request_buffer_is_erased_on_every_path() {
        const PASSWORD: &str = "correct horse battery staple";
        let request = ElevateRequest::Verify {
            password: Secret::new(PASSWORD),
        };

        // The broker answered. The exchange really did put the plaintext on
        // the stack, and the guard the caller wraps it in takes it away.
        let mut reply = [0u8; ELEVATE_MAX_REPLY];
        seam::arm(u64::try_from(head_reply_len()).expect("reply length fits"));
        let mut buf = Wiped::<ELEVATE_MAX_REQUEST>::new();
        assert!(
            elevate_exchange(0x1234, &request, &mut buf[..], &mut reply).is_ok(),
            "the armed seam answers the call"
        );
        assert!(
            contains(&buf[..], PASSWORD.as_bytes()),
            "the encoded request carried the plaintext password"
        );
        buf.wipe();
        assert_eq!(buf[..], [0u8; ELEVATE_MAX_REQUEST][..]);

        // The broker refused. A refusal leaves exactly the same plaintext
        // behind — this is the path a wrong password takes — and the same
        // guard erases it.
        let refused = Errno::PermissionDenied.to_syscall();
        seam::arm(u64::from_ne_bytes(refused.to_ne_bytes()));
        let mut buf = Wiped::<ELEVATE_MAX_REQUEST>::new();
        assert_eq!(
            elevate_exchange(0x1234, &request, &mut buf[..], &mut reply),
            Err(Errno::PermissionDenied)
        );
        assert!(contains(&buf[..], PASSWORD.as_bytes()));
        buf.wipe();
        assert_eq!(buf[..], [0u8; ELEVATE_MAX_REQUEST][..]);
    }

    /// The encoded length of a reply that carries no captured output —
    /// what the broker answers every form but a capture with.
    fn head_reply_len() -> usize {
        ElevateReply::Verified
            .encode(&mut [0u8; ELEVATE_MAX_REPLY])
            .expect("the head always encodes")
    }

    /// Whether `haystack` contains `needle` anywhere.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|run| run == needle)
    }

    #[test]
    fn port_bind_marshals_endpoint_and_bounds() {
        let (number, args) = capture(0, || {
            assert_eq!(port_bind(0x5EAD_0001, 40, 8), 0);
        });
        assert_eq!(number, NUM_PORT_BIND);
        assert_eq!(args[0], 0x5EAD_0001);
        assert_eq!(args[1], 40);
        assert_eq!(args[2], 8);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn port_bind_surfaces_negative_errno_encoding() {
        // `AlreadyExists` (a clashing id) is encoded as the two's-complement
        // negation; the wrapper hands that signed value back unchanged.
        let want = tairix_abi::Errno::AlreadyExists.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(port_bind(0x5EAD_0001, 40, 8), want);
        });
    }

    #[test]
    fn ipc_recv_marshals_endpoint_buffers_and_sender_out() {
        let mut buf = [0u8; 40];
        let mut sender = [0u8; tairix_abi::ORIGIN_WIRE_LEN];
        let buf_ptr = buf.as_mut_ptr() as usize as u64;
        let sender_ptr = sender.as_mut_ptr() as usize as u64;
        let (number, args) = capture(12, || {
            assert_eq!(ipc_recv(0x5EAD_0001, &mut buf, &mut sender), Ok(12));
        });
        assert_eq!(number, NUM_IPC_RECV);
        assert_eq!(args[0], 0x5EAD_0001);
        assert_eq!(args[1], buf_ptr);
        assert_eq!(args[2], 40);
        assert_eq!(args[3], sender_ptr);
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn ipc_recv_surfaces_negative_errno_encoding() {
        // `WouldBlock` (an empty mailbox) is the retryable signal the
        // caller parks on; the wrapper hands the signed value back.
        let mut buf = [0u8; 8];
        let mut sender = [0u8; tairix_abi::ORIGIN_WIRE_LEN];
        let want = tairix_abi::Errno::WouldBlock.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(ipc_recv(9, &mut buf, &mut sender), Err(want));
        });
    }

    #[test]
    fn port_resolve_marshals_name_pointer_and_len() {
        let name = *b"desktop.pointer";
        let (number, args) = capture(7, || {
            assert_eq!(port_resolve(&name), 7);
        });
        assert_eq!(number, NUM_PORT_RESOLVE);
        assert_eq!(args[0], name.as_ptr() as usize as u64);
        assert_eq!(args[1], name.len() as u64);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn port_resolve_surfaces_negative_errno_encoding() {
        // `NotFound` (nothing published under the name) comes back as the
        // two's-complement negation; the wrapper hands it back unchanged.
        let name = *b"desktop.pointer";
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(port_resolve(&name), want);
        });
    }

    #[test]
    fn stream_read_marshals_fd_pointer_and_len() {
        let mut buffer = [0u8; 16];
        let ptr = buffer.as_mut_ptr() as usize as u64;
        let (number, args) = capture(7, || {
            assert_eq!(stream_read_result(STDIN, &mut buffer, 0), Ok(7));
        });
        assert_eq!(number, NUM_STREAM_READ);
        assert_eq!(args[0], u64::from(STDIN));
        assert_eq!(args[1], ptr);
        assert_eq!(args[2], 16);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn spawn_marshals_path_pointer_len_and_inherit() {
        let path = *b"/System/Commands/elsh.app/Run";
        let (number, args) = capture(7, || {
            assert_eq!(spawn(&path), 7);
        });
        assert_eq!(number, NUM_SPAWN);
        assert_eq!(args[0], path.as_ptr() as usize as u64);
        assert_eq!(args[1], path.len() as u64);
        // Slots 2/3 carry the encoded attach block (`plans/SPAWN.md`
        // SP10): a live pointer of exactly the fixed length. The block's
        // bytes are freed when the wrapper returns (the seam records only
        // the registers); content fidelity — the plain `spawn` carrying
        // both inherit sentinels — is the `SpawnAttach` codec's contract,
        // covered by its `tairix_abi` round-trip tests.
        assert_ne!(args[2], 0);
        assert_eq!(args[3], tairix_abi::SPAWN_ATTACH_LEN as u64);
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn spawn_attached_marshals_the_attach_and_strings_blocks() {
        let path = *b"/System/Commands/wc.app/Run";
        let attach = tairix_abi::SpawnAttach {
            wires: [
                tairix_abi::FdWire::Handle(4),
                tairix_abi::FdWire::Inherit,
                tairix_abi::FdWire::Inherit,
                tairix_abi::FdWire::Inherit,
            ],
            ..tairix_abi::SpawnAttach::INHERIT
        };
        let args: [&[u8]; 1] = [b"wc"];
        let (number, raw) = capture(21, || {
            assert_eq!(spawn_attached(&path, &attach, &args, &[]), 21);
        });
        assert_eq!(number, NUM_SPAWN);
        assert_eq!(raw[0], path.as_ptr() as usize as u64);
        assert_eq!(raw[1], path.len() as u64);
        assert_ne!(raw[2], 0);
        assert_eq!(raw[3], tairix_abi::SPAWN_ATTACH_LEN as u64);
        assert_ne!(raw[4], 0);
        let expected_len = tairix_abi::process_start_encoded_len(&args, &[]).expect("sized") as u64;
        assert_eq!(raw[5], expected_len);
    }

    #[test]
    fn spawn_attached_in_names_its_directory_from_the_working_directory() {
        let home = *b"/Users/ada";
        let attach = in_directory(&tairix_abi::SpawnAttach::INHERIT, &home).expect("a short path");
        assert_eq!(
            attach.working_directory,
            Some(PathAt {
                dirfd: FD_CWD,
                len: 10,
                path: home.as_ptr() as usize as u64,
            })
        );
        let path = *b"/System/Commands/elsh.app/Run";
        let (number, raw) = capture(5, || {
            assert_eq!(
                spawn_attached_in(&path, &tairix_abi::SpawnAttach::INHERIT, &home, &[], &[]),
                5
            );
        });
        assert_eq!(number, NUM_SPAWN);
        assert_eq!(raw[3], tairix_abi::SPAWN_ATTACH_LEN as u64);
    }

    #[test]
    fn pipe_create_marshals_the_out_pointer_and_decodes_the_pair() {
        let (number, args) = capture(0, || {
            // The seam returns 0 (success) without writing the out-param,
            // so the decoded pair is the zeroed default — the marshalling,
            // not the kernel's fd choice, is under test.
            assert_eq!(pipe_create(), Ok((0, 0)));
        });
        assert_eq!(number, NUM_PIPE_CREATE);
        assert_ne!(args[0], 0);
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
        // A refusal surfaces the negative errno register verbatim.
        let (_, _) = capture(refusal(tairix_abi::Errno::BadAddress), || {
            assert_eq!(
                pipe_create(),
                Err(tairix_abi::Errno::BadAddress.to_syscall())
            );
        });
    }

    /// A child spawned over a pipe pair leaves no end open where a step is
    /// refused, and the parent keeps only its own two ends where none is.
    #[test]
    fn a_piped_spawn_closes_every_end_it_does_not_hand_back() {
        let path: &[u8] = b"/System/Components/recorder.app/Run";
        let attach = |wires| tairix_abi::SpawnAttach {
            wires,
            ..tairix_abi::SpawnAttach::INHERIT
        };
        let closes = || {
            seam::calls()
                .iter()
                .filter(|(number, _)| *number == NUM_FS_CLOSE)
                .count()
        };
        seam::arm_script(&[0], refusal(Errno::LimitExceeded));
        assert_eq!(
            spawn_piped(path, &[path], attach),
            Err(Errno::LimitExceeded)
        );
        assert_eq!(closes(), 2, "the first pipe's two ends");
        seam::arm_script(&[0, 0], refusal(Errno::NotFound));
        assert_eq!(spawn_piped(path, &[path], attach), Err(Errno::NotFound));
        assert_eq!(closes(), 4, "both pipes' four ends");
        seam::arm_script(&[0, 0, 42], 0);
        assert_eq!(spawn_piped(path, &[path], attach), Ok((42, 0, 0)));
        assert!(seam::calls().iter().any(|(number, _)| *number == NUM_SPAWN));
        assert_eq!(closes(), 2, "the child's two ends, the parent's kept");
    }

    #[test]
    fn spawn_with_marshals_the_encoded_startup_strings_block() {
        let path = *b"/System/Commands/man.app/Run";
        let args: [&[u8]; 2] = [b"man", b"ps"];
        let envs: [&[u8]; 1] = [b"LANG=fr-FR"];
        let (number, raw) = capture(11, || {
            assert_eq!(
                spawn_with(&path, CONSOLE_INHERIT, SPAWN_UID_INHERIT, &args, &envs),
                11
            );
        });
        assert_eq!(number, NUM_SPAWN);
        assert_eq!(raw[0], path.as_ptr() as usize as u64);
        assert_eq!(raw[1], path.len() as u64);
        assert_ne!(raw[2], 0);
        assert_eq!(raw[3], tairix_abi::SPAWN_ATTACH_LEN as u64);
        // Slots 4/5 carry the encoded `PSV1` block: a live (non-null)
        // pointer whose length is exactly what the one shared encoder
        // computes for these strings. The block's own bytes are freed when
        // `spawn_with` returns (the seam records only the registers), so
        // content fidelity is the encoder's contract, covered by the
        // `tairix_abi::process` round-trip tests — asserting the marshalled
        // shape here is the wrapper's whole obligation.
        assert_ne!(raw[4], 0);
        let expected_len =
            tairix_abi::process_start_encoded_len(&args, &envs).expect("sized") as u64;
        assert_eq!(raw[5], expected_len);
    }

    #[test]
    fn spawn_in_marshals_the_attach_block_and_no_strings() {
        let path = *b"/System/Services/login.app/Run";
        let attach = tairix_abi::SpawnAttach {
            target_uid: 1000,
            console: 1,
            session: tairix_abi::SpawnSession::New,
            ..tairix_abi::SpawnAttach::INHERIT
        };
        let (number, args) = capture(9, || {
            assert_eq!(spawn_in(&path, &attach), 9);
        });
        assert_eq!(number, NUM_SPAWN);
        assert_eq!(args[0], path.as_ptr() as usize as u64);
        assert_eq!(args[1], path.len() as u64);
        assert_ne!(args[2], 0);
        assert_eq!(args[3], tairix_abi::SPAWN_ATTACH_LEN as u64);
        assert_eq!(
            &args[4..],
            &[0, 0],
            "the child keeps its registered arguments"
        );
    }

    #[test]
    fn console_count_marshals_no_arguments_and_surfaces_count() {
        let (number, args) = capture(2, || {
            assert_eq!(console_count(), 2);
        });
        assert_eq!(number, NUM_CONSOLE_COUNT);
        assert_eq!(args, [0; 6]);
    }

    #[test]
    fn console_adopt_marshals_the_grant_mode_and_reach_and_decodes_refusals() {
        let reach = DmaReach::new(32).expect("a reach");
        let (number, args) = capture(refusal(Errno::Busy), || {
            assert_eq!(console_adopt(7, 1280, 800, reach), Err(Errno::Busy));
        });
        assert_eq!(number, NUM_CONSOLE_ADOPT);
        assert_eq!(args[..4], [7, 1280, 800, 32]);
        assert_ne!(args[4], 0);
        assert_eq!(
            args[5],
            tairix_abi::driver::display::HostedConsole::WIRE_LEN as u64
        );
        capture(15, || {
            assert!(
                console_adopt(7, 1280, 800, reach).is_err(),
                "a short record is refused"
            );
        });
    }

    #[test]
    fn console_damage_answers_none_when_nothing_is_owed() {
        let (number, args) = capture(0, || {
            assert_eq!(console_damage(), Ok(None));
        });
        assert_eq!(number, NUM_CONSOLE_DAMAGE);
        assert_ne!(args[0], 0);
        assert_eq!(
            args[1],
            tairix_abi::driver::display::DamageRect::WIRE_LEN as u64
        );
        capture(refusal(Errno::PermissionDenied), || {
            assert_eq!(console_damage(), Err(Errno::PermissionDenied));
        });
    }

    #[test]
    fn console_relinquish_marshals_no_arguments() {
        let (number, args) = capture(0, || {
            assert_eq!(console_relinquish(), Ok(()));
        });
        assert_eq!(number, NUM_CONSOLE_RELINQUISH);
        assert_eq!(args, [0; 6]);
        capture(refusal(Errno::NotFound), || {
            assert_eq!(console_relinquish(), Err(Errno::NotFound));
        });
    }

    #[test]
    fn set_input_mode_marshals_stdin_fd_and_the_mode() {
        // Each mode marshals fd 0 and its own wire discriminant.
        for mode in [InputMode::Cooked, InputMode::Secret, InputMode::Raw] {
            let (number, args) = capture(0, || {
                assert_eq!(set_input_mode(mode), 0);
            });
            assert_eq!(number, NUM_STREAM_INPUT_MODE);
            assert_eq!(args[0], u64::from(STDIN));
            assert_eq!(args[1], u64::from(mode.as_u32()));
            assert_eq!(&args[2..], &[0, 0, 0, 0]);
        }
    }

    #[test]
    fn key_inject_marshals_the_seat_edge_pointer_and_len() {
        let edge = KeyEdge {
            key: tairix_abi::input::PhysicalKey::A,
            pressed: true,
        };
        let want = i64::try_from(KeyEdge::WIRE_LEN).expect("WIRE_LEN fits an i64");
        let (number, args) = capture(KeyEdge::WIRE_LEN as u64, || {
            assert_eq!(key_inject(3, &edge), want);
        });
        assert_eq!(number, NUM_KEY_INJECT);
        assert_eq!(args[0], 3);
        assert_ne!(args[1], 0);
        assert_eq!(args[2], KeyEdge::WIRE_LEN as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn key_inject_surfaces_negative_errno_encoding() {
        let edge = KeyEdge {
            key: tairix_abi::input::PhysicalKey::ESCAPE,
            pressed: false,
        };
        let want = tairix_abi::Errno::NotImplemented.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(key_inject(0, &edge), want);
        });
    }

    #[test]
    fn display_acquire_and_release_marshal_the_seat_id() {
        // A successful acquire returns the minted lease generation.
        let (number, args) = capture(1, || {
            assert_eq!(display_acquire(3), 1);
        });
        assert_eq!(number, NUM_DISPLAY_ACQUIRE);
        assert_eq!(args, [3, 0, 0, 0, 0, 0]);

        let (number, args) = capture(0, || {
            assert_eq!(display_release(3, ReleaseSurface::Text), 0);
        });
        assert_eq!(number, NUM_DISPLAY_RELEASE);
        assert_eq!(args, [3, 0, 0, 0, 0, 0]);

        // The hand-over disposition reaches the kernel as the second
        // argument: a release that drops it would replay the text console
        // over the gap between two graphical sessions.
        let (number, args) = capture(0, || {
            assert_eq!(display_release(3, ReleaseSurface::Handover), 0);
        });
        assert_eq!(number, NUM_DISPLAY_RELEASE);
        assert_eq!(args, [3, ReleaseSurface::Handover.as_u64(), 0, 0, 0, 0]);
    }

    #[test]
    fn seat_switch_revoke_and_give_marshal_their_arguments() {
        let (number, args) = capture(0, || {
            assert_eq!(seat_switch(0, 2), 0);
        });
        assert_eq!(number, NUM_SEAT_SWITCH);
        assert_eq!(args, [0, 2, 0, 0, 0, 0]);

        let (number, args) = capture(0, || {
            assert_eq!(seat_revoke(0), 0);
        });
        assert_eq!(number, NUM_SEAT_REVOKE);
        assert_eq!(args, [0; 6]);

        // The wrapper surfaces the raw `-errno` register unchanged.
        let want = tairix_abi::Errno::SeatNotOwner.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(seat_revoke(0), want);
        });

        let (number, args) = capture(0, || {
            assert_eq!(seat_give(3, 41), 0);
        });
        assert_eq!(number, NUM_SEAT_GIVE);
        assert_eq!(args, [3, 41, 0, 0, 0, 0]);
        let (_, _) = capture(neg, || {
            assert_eq!(seat_give(3, 41), want);
        });
    }

    #[test]
    fn spawn_prepare_marshals_the_path_and_surfaces_a_refusal() {
        let path = b"/System/Components/desktop.app/Run";
        let (number, args) = capture(0, || {
            assert_eq!(spawn_prepare(path), 0);
        });
        assert_eq!(number, NUM_SPAWN_PREPARE);
        assert_eq!(args, [path.as_ptr() as u64, path.len() as u64, 0, 0, 0, 0]);
        let want = tairix_abi::Errno::OutOfMemory.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(spawn_prepare(path), want);
        });
    }

    #[test]
    fn keyboard_read_marshals_the_seat_buffer_pointer_and_len() {
        use tairix_abi::input::KeyInput;
        let mut buf = [0u8; KeyInput::WIRE_LEN];
        let want = i64::try_from(KeyInput::WIRE_LEN).expect("WIRE_LEN fits an i64");
        let (number, args) = capture(KeyInput::WIRE_LEN as u64, || {
            assert_eq!(keyboard_read(3, &mut buf), want);
        });
        assert_eq!(number, NUM_KEYBOARD_READ);
        assert_eq!(args[0], 3);
        assert_ne!(args[1], 0);
        assert_eq!(args[2], KeyInput::WIRE_LEN as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn pointer_inject_marshals_the_seat_record_pointer_len_and_device_time() {
        let record = PointerInput::MovedBy { dx: 5, dy: -9 };
        let want = i64::try_from(PointerInput::WIRE_LEN).expect("WIRE_LEN fits an i64");
        for (at_ns, sent) in [
            (Some(77), 77),
            (None, tairix_abi::input::POINTER_EDGE_UNTIMED),
        ] {
            let (number, args) = capture(PointerInput::WIRE_LEN as u64, || {
                assert_eq!(pointer_inject(3, &record, at_ns), want);
            });
            assert_eq!(number, NUM_POINTER_INJECT);
            // arg 0 is the seat id; arg 1 the record buffer pointer; arg 2 its
            // WIRE_LEN; arg 3 the device time.
            assert_eq!(args[0], 3);
            assert_ne!(args[1], 0);
            assert_eq!(args[2], PointerInput::WIRE_LEN as u64);
            assert_eq!(&args[3..], &[sent, 0, 0]);
        }
    }

    #[test]
    fn pointer_read_marshals_the_seat_buffer_pointer_and_len() {
        use tairix_abi::input::TimedPointer;
        let mut buf = [0u8; TimedPointer::WIRE_LEN];
        let want = i64::try_from(TimedPointer::WIRE_LEN).expect("WIRE_LEN fits an i64");
        let (number, args) = capture(TimedPointer::WIRE_LEN as u64, || {
            assert_eq!(pointer_read(3, &mut buf), want);
        });
        assert_eq!(number, NUM_POINTER_READ);
        assert_eq!(args[0], 3);
        assert_ne!(args[1], 0);
        assert_eq!(args[2], TimedPointer::WIRE_LEN as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn pointer_read_surfaces_negative_errno_encoding() {
        // A non-owner's drain is refused with `SeatNotOwner`; the wrapper
        // surfaces the raw `-errno` register unchanged.
        let mut buf = [0u8; tairix_abi::input::TimedPointer::WIRE_LEN];
        let want = tairix_abi::Errno::SeatNotOwner.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(pointer_read(0, &mut buf), want);
        });
    }

    #[test]
    fn touch_inject_and_read_marshal_the_seat_buffer_and_len() {
        use tairix_abi::touch::{TouchButtons, TouchExtent, TouchSurface};
        let frame = TouchFrame::new(
            1,
            TouchSurface::Clickpad,
            TouchButtons::NONE,
            TouchExtent::default(),
        );
        let want = i64::try_from(TouchFrame::WIRE_LEN).expect("WIRE_LEN fits an i64");
        let (number, args) = capture(TouchFrame::WIRE_LEN as u64, || {
            assert_eq!(touch_inject(3, &frame), want);
        });
        assert_eq!(number, NUM_TOUCH_INJECT);
        assert_eq!(args[0], 3);
        assert_ne!(args[1], 0);
        assert_eq!(args[2], TouchFrame::WIRE_LEN as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);

        let mut buf = [0u8; TouchFrame::WIRE_LEN];
        let (number, args) = capture(TouchFrame::WIRE_LEN as u64, || {
            assert_eq!(touch_read(3, &mut buf), want);
        });
        assert_eq!(number, NUM_TOUCH_READ);
        assert_eq!(args[0], 3);
        assert_ne!(args[1], 0);
        assert_eq!(args[2], TouchFrame::WIRE_LEN as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn fd_redeem_from_names_the_grantor_as_a_whole_instance() {
        let grantor = ProcId::from_raw([0xA5; tairix_abi::PROC_ID_LEN]);
        let (number, args) = capture(7, || {
            assert_eq!(fd_redeem_from(9, grantor), 7);
        });
        assert_eq!(number, NUM_FD_REDEEM_FROM);
        assert_eq!(args[0], 9);
        assert_ne!(args[1], 0, "the instance is passed by address");
        assert_eq!(
            args[2],
            u64::try_from(tairix_abi::PROC_ID_LEN).expect("fits"),
            "the whole instance, never a prefix"
        );
        assert_eq!(&args[3..], &[0, 0, 0]);

        // A handle the named grantor did not mint is refused, and the File
        // constructor passes the refusal through rather than wrapping it.
        seam::arm(refusal(Errno::NotFound));
        assert_eq!(
            File::from_delegation_by(9, grantor).err(),
            Some(Errno::NotFound.to_syscall())
        );
    }

    #[test]
    fn fd_grant_location_names_the_descriptor_and_a_whole_instance() {
        let recipient = ProcId::from_raw([0x5A; tairix_abi::PROC_ID_LEN]);
        let (number, args) = capture(3, || {
            assert_eq!(fd_grant_location(7, recipient), Ok(3));
        });
        assert_eq!(number, NUM_FD_GRANT_LOCATION);
        assert_eq!(args[0], 7);
        assert_ne!(args[1], 0, "the instance is passed by address");
        assert_eq!(
            args[2],
            u64::try_from(tairix_abi::PROC_ID_LEN).expect("fits")
        );
        assert_eq!(&args[3..], &[0, 0, 0]);
        seam::arm(refusal(Errno::OutOfRange));
        assert_eq!(fd_grant_location(7, recipient), Err(Errno::OutOfRange));
    }

    #[test]
    fn volume_detach_frames_its_request_and_reads_what_it_did() {
        use tairix_abi::volume::{
            DetachMode, VolumeDetachRequest, VOLUME_DETACH_LEN, VOLUME_LEFT_IN_USE,
        };
        let request = VolumeDetachRequest {
            volume_id: [7; 16],
            mode: DetachMode::Plain,
        };
        let (number, args) = capture(0, || {
            assert_eq!(volume_detach(&request), Ok(Detached::Gone));
        });
        assert_eq!(number, NUM_VOLUME_DETACH);
        assert_ne!(args[0], 0, "the frame is passed by address");
        assert_eq!(&args[1..], &[VOLUME_DETACH_LEN as u64, 0, 0, 0, 0]);
        capture(VOLUME_LEFT_IN_USE, || {
            assert_eq!(volume_detach(&request), Ok(Detached::LeftInUse));
        });
        seam::arm(refusal(Errno::Busy));
        assert_eq!(volume_detach(&request), Err(Errno::Busy));
        let nothing = VolumeDetachRequest {
            volume_id: [0; 16],
            mode: DetachMode::Plain,
        };
        assert_eq!(
            volume_detach(&nothing),
            Err(Errno::OutOfRange),
            "refused before the call"
        );
    }

    #[test]
    fn system_config_read_takes_no_answer_longer_than_its_buffer() {
        use tairix_abi::driver_store::SystemConfigFile;
        let mut out = [0u8; 32];
        let (number, args) = capture(5, || {
            assert_eq!(
                system_config_read(SystemConfigFile::Sharing, &mut out),
                Ok(5)
            );
        });
        assert_eq!(number, NUM_SYSTEM_CONFIG_READ);
        assert_eq!(args[0], u64::from(SystemConfigFile::Sharing.as_u8()));
        assert_ne!(args[1], 0, "the buffer is passed by address");
        assert_eq!(&args[2..], &[32, 0, 0, 0]);
        capture(33, || {
            assert_eq!(
                system_config_read(SystemConfigFile::System, &mut out),
                Err(Errno::LengthOutOfRange)
            );
        });
        seam::arm(refusal(Errno::NotImplemented));
        assert_eq!(
            system_config_read(SystemConfigFile::System, &mut out),
            Err(Errno::NotImplemented)
        );
    }

    #[test]
    fn fd_redeem_location_takes_no_answer_longer_than_its_buffer() {
        let grantor = ProcId::from_raw([0xA5; tairix_abi::PROC_ID_LEN]);
        let mut out = [0u8; 32];
        let (number, args) = capture(5, || {
            assert_eq!(fd_redeem_location(9, grantor, &mut out), Ok(5));
        });
        assert_eq!(number, NUM_FD_REDEEM_LOCATION);
        assert_eq!(args[0], 9);
        assert_ne!(args[1], 0, "the instance is passed by address");
        assert_eq!(
            args[2],
            u64::try_from(tairix_abi::PROC_ID_LEN).expect("fits")
        );
        assert_ne!(args[3], 0, "the buffer is passed by address");
        assert_eq!(args[4], 32);
        assert_eq!(args[5], 0);
        capture(33, || {
            assert_eq!(
                fd_redeem_location(9, grantor, &mut out),
                Err(Errno::LengthOutOfRange)
            );
        });
        seam::arm(refusal(Errno::PermissionDenied));
        assert_eq!(
            fd_redeem_location(9, grantor, &mut out),
            Err(Errno::PermissionDenied)
        );
    }

    #[test]
    fn shm_grant_marshals_the_region_the_endpoint_and_the_terms() {
        for terms in ShareTerms::ALL {
            let (number, args) = capture(5, || {
                assert_eq!(shm_grant(42, 0xD15_1001, terms), 5);
            });
            assert_eq!(number, NUM_SHM_GRANT);
            assert_eq!(args, [42, 0xD15_1001, terms.as_u32().into(), 0, 0, 0]);
        }
    }

    #[test]
    fn shm_grant_surfaces_negative_errno_encoding() {
        // A region the caller does not hold is refused with `NotFound`; the
        // wrapper surfaces the raw `-errno` register unchanged.
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(shm_grant(42, 0xD15_1001, ShareTerms::Open), want);
        });
    }

    #[test]
    fn call_peer_seat_marshals_endpoint_ticket_and_seat() {
        let (number, args) = capture(3, || {
            assert_eq!(
                call_peer_seat(0xD15_1001, 9, 0),
                Ok(core::num::NonZeroU64::new(3))
            );
        });
        assert_eq!(number, NUM_CALL_PEER_SEAT);
        assert_eq!(args[0], 0xD15_1001);
        assert_eq!(args[1], 9);
        assert_eq!(args[2], 0);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn shm_create_dma_marshals_the_grant_its_terms_and_the_out_pointer() {
        for caching in DmaCaching::ALL {
            let mut out = [0u64; 2];
            let (number, args) = capture(0x7000, || {
                let how = (DmaAccess::Read, caching);
                let base = shm_create_dma(3, 0x2000, DmaReach::of::<32>(), how, &mut out);
                assert_eq!(base, 0x7000);
            });
            assert_eq!(number, NUM_SHM_CREATE_DMA);
            assert_eq!(args[..5], [3, 0x2000, 32, 1, caching.as_u32().into()]);
            assert_eq!(args[5], out.as_ptr() as usize as u64);
        }
    }

    #[test]
    fn the_region_calls_marshal_their_handles_addresses_and_terms() {
        let grantor = ProcId::from_raw([0x5F; tairix_abi::PROC_ID_LEN]);
        let (number, args) = capture(0x10_0000, || {
            let mapped =
                dma_region_map(3, 9, grantor, 0x2000, DmaReach::of::<32>(), DmaAccess::Read);
            assert_eq!(mapped, 0x10_0000);
        });
        assert_eq!(number, NUM_DMA_REGION_MAP);
        assert_eq!(
            [args[0], args[1], args[3], args[4], args[5]],
            [3, 9, 0x2000, 32, 1]
        );
        assert_ne!(args[2], 0, "the identity's address");
        let (number, args) = capture(0, || assert_eq!(dma_region_unmap(3, 0x10_0000), 0));
        assert_eq!(number, NUM_DMA_REGION_UNMAP);
        assert_eq!(args, [3, 0x10_0000, 0, 0, 0, 0]);
        let (number, args) = capture(0x1000, || {
            assert_eq!(shm_sync(0x7000, 0x40, 0x2000), 0x1000);
        });
        assert_eq!(number, NUM_SHM_SYNC);
        assert_eq!(args, [0x7000, 0x40, 0x2000, 0, 0, 0]);
        let (number, args) = capture(0, || assert!(shm_lives(42)));
        assert_eq!((number, args), (NUM_SHM_LIVES, [42, 0, 0, 0, 0, 0]));
        let gone = u64::from_ne_bytes(tairix_abi::Errno::NotFound.to_syscall().to_ne_bytes());
        capture(gone, || assert!(!shm_lives(42)));
    }

    #[test]
    fn dma_alloc_marshals_the_grant_length_reach_and_out_pointer() {
        let mut device = 0u64;
        let (number, args) = capture(0x9000, || {
            assert_eq!(
                dma_alloc(5, 0x3000, DmaReach::of::<40>(), &mut device),
                0x9000
            );
        });
        assert_eq!(number, NUM_DMA_ALLOC);
        assert_eq!(&args[..3], &[5, 0x3000, 40]);
        assert_eq!(args[3], core::ptr::addr_of_mut!(device) as usize as u64);
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn shm_grant_peer_marshals_region_endpoint_and_ticket() {
        let (number, args) = capture(4, || {
            assert_eq!(shm_grant_peer(42, 0xD15_1001, 9), 4);
        });
        assert_eq!(number, NUM_SHM_GRANT_PEER);
        assert_eq!(&args[..3], &[42, 0xD15_1001, 9]);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn shm_grant_to_names_the_region_and_a_whole_instance() {
        let recipient = ProcId::from_raw([0x5A; tairix_abi::PROC_ID_LEN]);
        let (number, args) = capture(4, || {
            assert_eq!(shm_grant_to(42, recipient, ShareTerms::Lent), 4);
        });
        assert_eq!(number, NUM_SHM_GRANT_TO);
        assert_eq!(args[0], 42);
        assert_ne!(args[1], 0, "the instance is passed by address");
        assert_eq!(
            args[2],
            u64::try_from(tairix_abi::PROC_ID_LEN).expect("fits"),
            "the whole instance, never a prefix"
        );
        assert_eq!(&args[3..], &[u64::from(ShareTerms::Lent.as_u32()), 0, 0]);
    }

    #[test]
    fn call_peer_holds_marshals_endpoint_ticket_and_a_record_pointer() {
        let resource = tairix_abi::hwtree::HwResource::mmio(0xFE20_3004, 4);
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (number, args) = capture(neg, || {
            assert_eq!(call_peer_holds(0xD15_1001, 9, &resource), want);
        });
        assert_eq!(number, NUM_CALL_PEER_HOLDS);
        assert_eq!(&args[..2], &[0xD15_1001, 9]);
        assert_ne!(args[2], 0);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn call_peer_node_marshals_the_buffer_and_clamps_the_count_to_it() {
        let mut out = [0u8; tairix_abi::HwNode::WIRE_LEN];
        let (number, args) = capture(u64::MAX >> 1, || {
            assert_eq!(
                call_peer_node(0xD15_1001, 9, &mut out),
                Ok(tairix_abi::HwNode::WIRE_LEN)
            );
        });
        assert_eq!(number, NUM_CALL_PEER_NODE);
        assert_eq!(&args[..2], &[0xD15_1001, 9]);
        assert_ne!(args[2], 0);
        assert_eq!(args[3], tairix_abi::HwNode::WIRE_LEN as u64);
        assert_eq!(&args[4..], &[0, 0]);

        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let _ = capture(neg, || {
            assert_eq!(call_peer_node(0xD15_1001, 9, &mut out), Err(want));
        });
    }

    #[test]
    fn call_peer_port_marshals_its_three_ids_and_surfaces_a_refusal() {
        let (number, args) = capture(0, || {
            assert_eq!(call_peer_port(0xD15_1001, 9, 0x9047_0001), Ok(()));
        });
        assert_eq!(number, NUM_CALL_PEER_PORT);
        assert_eq!(args, [0xD15_1001, 9, 0x9047_0001, 0, 0, 0]);
        seam::arm(refusal(Errno::PermissionDenied));
        assert_eq!(
            call_peer_port(0xD15_1001, 9, 0x9047_0002),
            Err(Errno::PermissionDenied)
        );
    }

    /// A seat given to the peer and not yet taken has no lease's generation,
    /// and an eviction keeps its own distinct refusal.
    #[test]
    fn call_peer_seat_tells_a_waiting_peer_from_a_refused_one() {
        let (_, _) = capture(0, || {
            assert_eq!(call_peer_seat(0xD15_1001, 9, 0), Ok(None));
        });
        let refused = Errno::SeatRevoked;
        let neg = u64::from_ne_bytes(refused.to_syscall().to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(call_peer_seat(0xD15_1001, 9, 0), Err(refused));
        });
    }

    #[test]
    fn set_input_mode_surfaces_negative_errno_encoding() {
        // A console-less build refuses the mode change with
        // `NotImplemented`; the wrapper surfaces the raw `-errno` register
        // unchanged.
        let want = tairix_abi::Errno::NotImplemented.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(set_input_mode(InputMode::Cooked), want);
        });
    }

    #[test]
    fn spawn_surfaces_negative_errno_encoding() {
        // `NotFound` (7) is encoded by the kernel as the two's-complement
        // negation; the wrapper hands that signed value back unchanged. The
        // register carries the raw bit pattern, so reinterpret rather than
        // sign-loss-cast it.
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(spawn(b"/nope"), want);
        });
    }

    #[test]
    fn yield_now_issues_the_yield_syscall_with_no_arguments() {
        let (number, args) = capture(0, yield_now);
        assert_eq!(number, NUM_YIELD);
        assert_eq!(&args, &[0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn mem_map_marshals_len_flags_and_addr_hint() {
        // A FIXED placement at a page-aligned hint; the kernel returns the
        // base address, which the wrapper surfaces as a non-negative i64.
        let base = 0x10_0100_0000u64;
        let want = i64::try_from(base).expect("base fits an i64");
        let (number, args) = capture(base, || {
            assert_eq!(mem_map(0x2000, MapFlags::FIXED, base), want);
        });
        assert_eq!(number, NUM_MEM_MAP);
        assert_eq!(args[0], 0x2000);
        assert_eq!(args[1], u64::from(MapFlags::FIXED.bits()));
        assert_eq!(args[2], base);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn mem_map_surfaces_negative_errno_encoding() {
        // `OutOfMemory` is encoded by the kernel as the two's-complement
        // negation; the wrapper hands that signed value back unchanged.
        let want = tairix_abi::Errno::OutOfMemory.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(mem_map(0x1000, MapFlags::empty(), 0), want);
        });
    }

    #[test]
    fn mem_unmap_marshals_base_and_len() {
        let base = 0x10_0100_0000u64;
        let (number, args) = capture(0, || {
            assert_eq!(mem_unmap(base, 0x2000), 0);
        });
        assert_eq!(number, NUM_MEM_UNMAP);
        assert_eq!(args[0], base);
        assert_eq!(args[1], 0x2000);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn mem_pin_issues_the_pin_syscall_with_no_arguments() {
        let (number, args) = capture(0, || {
            assert_eq!(mem_pin(), 0);
        });
        assert_eq!(number, NUM_MEM_PIN);
        assert_eq!(&args, &[0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn peer_watch_marshals_the_op_and_the_instance_and_a_take_reads_it_back() {
        let peer = ProcId::from_raw([0x3C; tairix_abi::PROC_ID_LEN]);
        for (op, call) in [
            (
                PeerWatchOp::Watch,
                peer_watch as fn(ProcId) -> Result<(), Errno>,
            ),
            (PeerWatchOp::Unwatch, peer_unwatch),
        ] {
            let (number, args) = capture(0, || {
                assert_eq!(call(peer), Ok(()));
            });
            assert_eq!(number, NUM_PEER_WATCH);
            assert_eq!(args[0], u64::from(op.as_u32()));
            assert_eq!(args[2], tairix_abi::PROC_ID_LEN as u64);
            assert_eq!(&args[3..], &[0, 0, 0]);
        }
        let (number, args) = capture(refusal(Errno::WouldBlock), || {
            assert_eq!(peer_exit_take(), Err(Errno::WouldBlock));
        });
        assert_eq!(number, NUM_PEER_WATCH);
        assert_eq!(args[0], u64::from(PeerWatchOp::Take.as_u32()));
        let (_, _) = capture(refusal(Errno::NotFound), || {
            assert_eq!(peer_watch(peer), Err(Errno::NotFound));
        });
    }

    #[test]
    fn port_admit_names_the_port_and_the_endpoint_whose_server_it_admits() {
        let (number, args) = capture(0, || {
            assert_eq!(
                port_admit(0x5553_0000_0000_2A01, 0x0055_5242_0000_0000),
                Ok(())
            );
        });
        assert_eq!(number, NUM_PORT_ADMIT);
        assert_eq!(&args[..2], &[0x5553_0000_0000_2A01, 0x0055_5242_0000_0000]);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
        let (_, _) = capture(refusal(Errno::PermissionDenied), || {
            assert_eq!(port_admit(7, 9), Err(Errno::PermissionDenied));
        });
    }

    #[test]
    fn signal_intake_marshals_each_op() {
        for op in [
            SignalIntakeOp::Enable,
            SignalIntakeOp::Disable,
            SignalIntakeOp::Take,
        ] {
            let (number, args) = capture(0, || {
                assert_eq!(signal_intake(op), 0);
            });
            assert_eq!(number, NUM_SIGNAL_INTAKE);
            assert_eq!(args[0], u64::from(op.as_u32()));
            assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
        }
    }

    #[test]
    fn signal_intake_surfaces_negative_errno_encoding() {
        // An empty intake's `Take` surfaces the typed non-blocking answer
        // unchanged so the caller parks on its wait-set, never a poll loop.
        let want = tairix_abi::Errno::WouldBlock.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(signal_intake(SignalIntakeOp::Take), want);
        });
    }

    #[test]
    fn mem_pin_surfaces_negative_errno_encoding() {
        // A refused pin (no capability, or over the pinned-memory bound)
        // surfaces unchanged so the caller can degrade gracefully.
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(mem_pin(), want);
        });
    }

    #[test]
    fn sched_set_realtime_marshals_the_class_boolean() {
        // Entering the real-time class marshals `1`; leaving marshals `0`.
        let (number, args) = capture(0, || {
            assert_eq!(sched_set_realtime(true), 0);
        });
        assert_eq!(number, NUM_SCHED_SET_REALTIME);
        assert_eq!(args[0], 1);
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);

        let (number, args) = capture(0, || {
            assert_eq!(sched_set_realtime(false), 0);
        });
        assert_eq!(number, NUM_SCHED_SET_REALTIME);
        assert_eq!(args[0], 0);
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn sched_set_realtime_surfaces_negative_errno_encoding() {
        // A refused entry (no capability) surfaces unchanged so the driver
        // can report the refusal rather than silently run time-shared.
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(sched_set_realtime(true), want);
        });
    }

    #[test]
    fn mem_unpin_issues_the_unpin_syscall_with_no_arguments() {
        let (number, args) = capture(0, || {
            assert_eq!(mem_unpin(), 0);
        });
        assert_eq!(number, NUM_MEM_UNPIN);
        assert_eq!(&args, &[0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn file_map_marshals_fd_offset_and_len() {
        let base = 0x30_0000_0000u64;
        let want = i64::try_from(base).expect("base fits an i64");
        let (number, args) = capture(base, || {
            assert_eq!(file_map(7, 0x3000, 0x4001), want);
        });
        assert_eq!(number, NUM_FILE_MAP);
        assert_eq!(args[0], 7);
        assert_eq!(args[1], 0x3000);
        assert_eq!(args[2], 0x4001);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn file_unmap_marshals_base_and_len_and_surfaces_errno() {
        let base = 0x30_0000_0000u64;
        let (number, args) = capture(0, || {
            assert_eq!(file_unmap(base, 0x4001), 0);
        });
        assert_eq!(number, NUM_FILE_UNMAP);
        assert_eq!(args[0], base);
        assert_eq!(args[1], 0x4001);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);

        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(file_unmap(base, 0x4001), want);
        });
    }

    #[test]
    fn mem_unmap_surfaces_negative_errno_encoding() {
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(mem_unmap(0x10_0100_0000, 0x1000), want);
        });
    }

    /// The `-errno` the wrapper reports when the "kernel" (the seam, which
    /// writes nothing) claims success but the local record is undecodable —
    /// the fail-closed decode path a mocked success always takes.
    fn undecodable_record() -> i64 {
        tairix_abi::Errno::OutOfRange.to_syscall()
    }

    #[test]
    fn wait_marshals_pid_flags_and_record_pointer() {
        let mut status = WaitStatus::Exited(0);
        // The seam cannot write the status record, so a mocked "success"
        // leaves the zeroed (reserved-kind) record in place and the wrapper
        // refuses it fail-closed rather than fabricating a status.
        let (number, args) = capture(5, || {
            assert_eq!(
                wait(9, &mut status, WaitFlags::STOPPED),
                undecodable_record()
            );
        });
        assert_eq!(number, NUM_WAIT);
        assert_eq!(args[0], 9);
        // The record pointer names the wrapper's local record (non-null).
        assert_ne!(args[1], 0);
        // The caller's flag set reaches the register verbatim.
        assert_eq!(args[2], u64::from(WaitFlags::STOPPED.bits()));
        assert_eq!(&args[3..], &[0, 0, 0]);
        // The out-status was left untouched by the refused decode.
        assert_eq!(status, WaitStatus::Exited(0));
    }

    #[test]
    fn wait_marshals_wait_any_as_a_sign_extended_minus_one() {
        let mut status = WaitStatus::Exited(0);
        let (number, args) = capture(3, || {
            assert_eq!(
                wait(tairix_abi::WAIT_PID_ANY, &mut status, WaitFlags::empty()),
                undecodable_record()
            );
        });
        assert_eq!(number, NUM_WAIT);
        // `WAIT_PID_ANY` (-1) sign-extends to all-ones in the argument register.
        assert_eq!(args[0], u64::MAX);
        // A blocking wait with no options carries an empty flag set.
        assert_eq!(args[2], 0);
    }

    #[test]
    fn wait_surfaces_negative_errno_encoding() {
        // `NotFound` (no such child) is encoded as the two's-complement
        // negation; the wrapper hands that signed value back unchanged and
        // leaves `status` untouched.
        let mut status = WaitStatus::Exited(7);
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(wait(9, &mut status, WaitFlags::empty()), want);
        });
        assert_eq!(status, WaitStatus::Exited(7));
    }

    #[test]
    fn try_wait_marshals_the_nonblock_flag() {
        let mut status = WaitStatus::Exited(0);
        let (number, args) = capture(5, || {
            assert_eq!(try_wait(9, &mut status), undecodable_record());
        });
        assert_eq!(number, NUM_WAIT);
        assert_eq!(args[0], 9);
        assert_ne!(args[1], 0);
        // The only difference from a blocking `wait` is the NONBLOCK flag in
        // the third argument slot.
        assert_eq!(args[2], u64::from(WaitFlags::NONBLOCK.bits()));
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn try_wait_surfaces_would_block_encoding() {
        // A still-running child is reported as the two's-complement negation
        // of `WouldBlock`; the wrapper hands that signed value back unchanged
        // so the caller can retry rather than treating it as a hard failure.
        let mut status = WaitStatus::Exited(0);
        let want = tairix_abi::Errno::WouldBlock.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(try_wait(9, &mut status), want);
        });
    }

    #[test]
    fn console_foreground_marshals_fd_and_signed_pid() {
        let (number, args) = capture(0, || {
            assert_eq!(console_foreground(STDIN, 9), 0);
        });
        assert_eq!(number, NUM_CONSOLE_FOREGROUND);
        assert_eq!(args[0], u64::from(STDIN));
        assert_eq!(args[1], 9);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
        // Clearing passes the `0` sentinel through unchanged.
        let (_, args) = capture(0, || {
            assert_eq!(console_foreground(STDIN, 0), 0);
        });
        assert_eq!(args[1], 0);
    }

    #[test]
    fn foreground_held_marshals_fd_and_reads_the_two_answers() {
        for (answer, held) in [(0, false), (1, true)] {
            let (number, args) = capture(answer, || {
                assert_eq!(foreground_held(STDIN), Ok(held));
            });
            assert_eq!(number, NUM_FOREGROUND_HELD);
            assert_eq!(args, [u64::from(STDIN), 0, 0, 0, 0, 0]);
        }
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let (_, _) = capture(u64::from_ne_bytes(want.to_ne_bytes()), || {
            assert_eq!(foreground_held(STDIN), Err(tairix_abi::Errno::NotFound));
        });
    }

    #[test]
    fn console_foreground_surfaces_negative_errno_encoding() {
        // A non-child target is refused with `NotFound`; the wrapper hands
        // the signed encoding back unchanged.
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(console_foreground(STDIN, 9), want);
        });
    }

    #[test]
    fn signal_marshals_pid_and_signal_discriminant() {
        let (number, args) = capture(0, || {
            assert_eq!(signal(9, Signal::Continue), 0);
        });
        assert_eq!(number, NUM_SIGNAL);
        assert_eq!(args[0], 9);
        assert_eq!(args[1], u64::from(Signal::Continue.as_u32()));
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn signal_surfaces_negative_errno_encoding() {
        // `NotImplemented` (no producer installed yet) is encoded as the
        // two's-complement negation; the wrapper hands it back unchanged.
        let want = tairix_abi::Errno::NotImplemented.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(signal(9, Signal::Kill), want);
        });
    }

    #[test]
    fn sched_set_priority_marshals_pid_and_level_discriminant() {
        let (number, args) = capture(0, || {
            assert_eq!(sched_set_priority(9, SchedPriority::Low), 0);
        });
        assert_eq!(number, NUM_SCHED_SET_PRIORITY);
        assert_eq!(args[0], 9);
        assert_eq!(args[1], u64::from(SchedPriority::Low.as_u32()));
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn sched_set_priority_surfaces_negative_errno_encoding() {
        // A raise without `CAP_PROC_CONTROL` is refused; the wrapper hands
        // the signed encoding back unchanged.
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(sched_set_priority(9, SchedPriority::High), want);
        });
    }

    #[test]
    fn system_power_marshals_the_action_discriminant() {
        for action in [PowerAction::PowerOff, PowerAction::Restart] {
            let (number, args) = capture(0, || {
                let _ = system_power(action);
            });
            assert_eq!(number, NUM_SYSTEM_POWER);
            assert_eq!(args[0], u64::from(action.as_u32()));
            assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
        }
    }

    #[test]
    fn system_power_surfaces_negative_errno_encoding() {
        // A caller without `CAP_SYSTEM_POWER` is refused and the call comes
        // back; the wrapper hands the signed encoding on unchanged.
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(system_power(PowerAction::PowerOff), want);
        });
    }

    #[test]
    fn rlimit_get_marshals_kind_and_pointer_and_decodes_result() {
        // The seam returns 0 (success) and leaves the buffer zeroed, so the
        // wrapper decodes a `{soft: 0, hard: 0}` limit and reports it.
        let (number, args) = capture(0, || {
            assert_eq!(
                rlimit_get(LimitKind::Processes),
                Ok(ResourceLimit::new(0, 0).expect("well-formed"))
            );
        });
        assert_eq!(number, NUM_RLIMIT_GET);
        assert_eq!(args[0], u64::from(LimitKind::Processes.as_u32()));
        assert_ne!(args[1], 0); // a non-null out pointer
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn rlimit_get_surfaces_negative_errno_encoding() {
        let want = tairix_abi::Errno::OutOfRange.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(rlimit_get(LimitKind::OpenFiles), Err(want));
        });
    }

    #[test]
    fn rlimit_set_marshals_kind_and_pointer() {
        let limit = ResourceLimit::new(0x1000, 0x2000).expect("well-formed");
        let (number, args) = capture(0, || {
            assert_eq!(rlimit_set(LimitKind::AddressSpaceBytes, limit), 0);
        });
        assert_eq!(number, NUM_RLIMIT_SET);
        assert_eq!(args[0], u64::from(LimitKind::AddressSpaceBytes.as_u32()));
        assert_ne!(args[1], 0); // a non-null value pointer
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn rlimit_set_surfaces_negative_errno_encoding() {
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(
                rlimit_set(LimitKind::StackBytes, ResourceLimit::UNLIMITED),
                want
            );
        });
    }

    #[test]
    fn i32_arg_sign_extends() {
        assert_eq!(i32_arg(0), 0);
        assert_eq!(i32_arg(1), 1);
        assert_eq!(i32_arg(-1), u64::MAX);
        assert_eq!(i32_arg(i32::MIN), 0xFFFF_FFFF_8000_0000);
    }

    #[test]
    fn clock_get_issues_a_zero_arg_trap_and_returns_the_reading() {
        let reading = 1_234_567_000u64;
        let (number, args) = capture(reading, || {
            assert_eq!(clock_get(), reading);
        });
        assert_eq!(number, NUM_CLOCK_GET);
        // `clock_get` takes no arguments and no memory operand.
        assert_eq!(args, [0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn boot_session_issues_a_zero_arg_trap_and_maps_the_reading() {
        let (number, args) = capture(BootSession::Graphical.as_u64(), || {
            assert_eq!(boot_session(), BootSession::Graphical);
        });
        assert_eq!(number, NUM_BOOT_SESSION_GET);
        // `boot_session_get` takes no arguments and no memory operand.
        assert_eq!(args, [0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn boot_session_fails_closed_on_an_unknown_or_error_reading() {
        // A discriminant this ABI does not define, and a negative (error)
        // return, both read as "no choice" so the stored default decides —
        // never a fabricated session.
        capture(9, || assert_eq!(boot_session(), BootSession::Unset));
        capture(u64::MAX, || assert_eq!(boot_session(), BootSession::Unset));
    }

    #[test]
    fn clock_delay_now_us_floors_nanoseconds_to_microseconds() {
        use tairix_abi::Delay;
        // 1_999 ns floors to 1 µs — never rounds up past the true reading.
        let (number, _) = capture(1_999, || {
            assert_eq!(ClockDelay::new().now_us(), 1);
        });
        assert_eq!(number, NUM_CLOCK_GET);
    }

    #[test]
    fn park_until_ns_returns_immediately_for_a_past_deadline() {
        // A deadline already reached must not park even once (no needless
        // kernel round-trip).
        let mut parks = 0u32;
        let mut park = |_| {
            parks += 1;
            true
        };
        park_until_ns(100, || 100, &mut park);
        park_until_ns(50, || 100, &mut park);
        assert_eq!(parks, 0);
    }

    #[test]
    fn park_until_ns_stops_when_the_park_can_no_longer_block() {
        let mut parks = 0u32;
        park_until_ns(
            1_000,
            || 0,
            |_| {
                parks += 1;
                false
            },
        );
        assert_eq!(parks, 1, "a refused park is not retried against the clock");
    }

    #[test]
    fn park_until_ns_grants_the_full_remainder_and_reparks_on_an_early_wake() {
        // The park is granted exactly the remaining window, so the kernel's
        // one-shot deadline wakes the task once; a spurious early wake
        // re-parks for what is left rather than returning short.
        let clock = core::cell::Cell::new(0u64);
        let granted = core::cell::RefCell::new(alloc::vec::Vec::new());
        park_until_ns(
            1_000,
            || clock.get(),
            |remaining| {
                granted.borrow_mut().push(remaining);
                // The first wake is spurious (the clock is only half way);
                // the second reaches the deadline.
                clock.set(if clock.get() == 0 { 400 } else { 1_000 });
                true
            },
        );
        assert_eq!(granted.into_inner(), alloc::vec![1_000, 600]);
    }

    #[test]
    fn notice_read_marshals_the_topic_buffer_and_len() {
        let mut buf = [0u8; tairix_abi::NOTICE_PAYLOAD_MAX];
        let (number, args) = capture(12, || {
            assert_eq!(notice_read(NoticeTopic::Desktop, &mut buf), 12);
        });
        assert_eq!(number, NUM_NOTICE_READ);
        assert_eq!(args[0], u64::from(NoticeTopic::Desktop.as_u32()));
        assert_ne!(args[1], 0); // a non-null out pointer
        assert_eq!(args[2], tairix_abi::NOTICE_PAYLOAD_MAX as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn notice_read_surfaces_a_refusal_unchanged() {
        // A topic nothing has published is `NotFound`; the wrapper hands the
        // signed encoding back rather than reporting a zero-length read.
        let mut buf = [0u8; tairix_abi::NOTICE_PAYLOAD_MAX];
        let neg = refusal(Errno::NotFound);
        let (_, _) = capture(neg, || {
            let ret = notice_read(NoticeTopic::Desktop, &mut buf);
            assert_eq!(Errno::from_syscall(ret), Errno::NotFound);
        });
    }

    #[test]
    fn a_notice_is_read_and_decoded_whole_or_refused() {
        let (number, _) = capture(0, || {
            assert_eq!(notice(NoticeTopic::Mounts), Ok(Notice::Mounts));
        });
        assert_eq!(number, NUM_NOTICE_READ);
        let (_, _) = capture(refusal(Errno::NotFound), || {
            assert_eq!(notice(NoticeTopic::Desktop), Err(Errno::NotFound));
        });
        let (_, _) = capture(3, || {
            assert_eq!(
                notice(NoticeTopic::Desktop),
                Err(Errno::LengthOutOfRange),
                "a payload not the topic's length"
            );
        });
    }

    #[test]
    fn notice_publish_marshals_the_topic_and_its_exact_payload_length() {
        let info = tairix_abi::desktop::DesktopInfo::new(
            800,
            600,
            100,
            tairix_abi::desktop::Appearance::Light,
        )
        .expect("a valid desktop");
        let (number, args) = capture(0, || {
            assert_eq!(notice_publish(&Notice::Desktop(info)), 0);
        });
        assert_eq!(number, NUM_NOTICE_PUBLISH);
        assert_eq!(args[0], u64::from(NoticeTopic::Desktop.as_u32()));
        assert_ne!(args[1], 0); // a non-null payload pointer
        assert_eq!(args[2], NoticeTopic::Desktop.payload_len() as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    /// A payload-less topic still marshals: zero length, and a pointer the
    /// kernel never reads through.
    #[test]
    fn notice_publish_marshals_a_payload_less_topic_as_zero_length() {
        let (number, args) = capture(0, || {
            let _ = notice_publish(&Notice::Mounts);
        });
        assert_eq!(number, NUM_NOTICE_PUBLISH);
        assert_eq!(args[0], u64::from(NoticeTopic::Mounts.as_u32()));
        assert_eq!(args[2], 0);
    }

    #[test]
    fn dma_quiesced_marshals_no_argument_and_surfaces_the_freed_bytes() {
        let (number, args) = capture(0x3000, || {
            assert_eq!(dma_quiesced(), 0x3000);
        });
        assert_eq!(number, NUM_DMA_QUIESCED);
        assert_eq!(args, [0; 6]);
    }

    #[test]
    fn the_dma_context_calls_marshal_their_handles_and_reach() {
        let mut charged = 0u64;
        let out = core::ptr::from_mut(&mut charged) as usize as u64;
        let (number, args) = capture(7, || {
            assert_eq!(dma_context_create(3, 1 << 28, &mut charged), 7);
        });
        assert_eq!(number, NUM_DMA_CONTEXT_CREATE);
        assert_eq!(args, [3, 1 << 28, out, 0, 0, 0]);
        for (call, expected) in [
            (dma_context_select as fn(u64) -> i64, NUM_DMA_CONTEXT_SELECT),
            (dma_context_end, NUM_DMA_CONTEXT_END),
        ] {
            let (number, args) = capture(0, || assert_eq!(call(7), 0));
            assert_eq!(number, expected);
            assert_eq!(args, [7, 0, 0, 0, 0, 0]);
        }
        let (number, args) = capture(0, || assert_eq!(device_reset(), 0));
        assert_eq!(number, NUM_DEVICE_RESET);
        assert_eq!(args, [0; 6]);
    }

    #[test]
    fn hw_tree_read_marshals_the_buffer_pointer_and_len() {
        let mut buf = [0u8; 256];
        let (number, args) = capture(16, || {
            assert_eq!(hw_tree_read(&mut buf), Ok(16));
        });
        assert_eq!(number, NUM_HW_TREE_READ);
        assert_ne!(args[0], 0); // a non-null out pointer
        assert_eq!(args[1], 256);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn hw_tree_read_clamps_an_oversized_count_to_the_buffer_length() {
        // A kernel count larger than the buffer is clamped, never trusted
        // into an out-of-bounds slice.
        let mut buf = [0u8; 8];
        let (_, _) = capture(9999, || {
            assert_eq!(hw_tree_read(&mut buf), Ok(8));
        });
    }

    #[test]
    fn hw_tree_read_surfaces_negative_errno_encoding() {
        // `BufferTooSmall` is encoded as the two's-complement negation; the
        // wrapper hands that signed value back unchanged.
        let mut buf = [0u8; 4];
        let want = tairix_abi::Errno::BufferTooSmall.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(hw_tree_read(&mut buf), Err(want));
        });
    }

    #[test]
    fn hw_tree_wait_marshals_generation_and_timeout() {
        let (number, args) = capture(0, || {
            assert_eq!(hw_tree_wait(7, u64::MAX), 0);
        });
        assert_eq!(number, NUM_HW_TREE_WAIT);
        assert_eq!(args[0], 7);
        assert_eq!(args[1], u64::MAX);
        // No memory operand.
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn hw_tree_wait_surfaces_negative_errno_encoding() {
        // `TimedOut` is encoded as the two's-complement negation; the
        // wrapper hands that signed value back unchanged.
        let want = tairix_abi::Errno::TimedOut.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(hw_tree_wait(3, 0), want);
        });
    }

    #[test]
    fn random_get_marshals_buffer_flags_and_clamps_the_count() {
        let mut buf = [0u8; 16];
        let ptr = buf.as_mut_ptr() as usize as u64;
        let (number, args) = capture(16, || {
            assert_eq!(random_get(&mut buf, RandomFlags::NON_BLOCKING), Ok(16));
        });
        assert_eq!(number, NUM_RANDOM_GET);
        assert_eq!(args[0], ptr);
        assert_eq!(args[1], 16);
        assert_eq!(args[2], u64::from(RandomFlags::NON_BLOCKING.bits()));
        assert_eq!(&args[3..], &[0, 0, 0]);
        // Defence in depth: a count past the buffer is clamped.
        let (_, _) = capture(9999, || {
            assert_eq!(random_get(&mut buf, RandomFlags::empty()), Ok(16));
        });
    }

    /// A caller of the checked draw never proceeds on bytes the kernel did not
    /// write: a refusal and a short draw both fail closed.
    #[test]
    fn the_checked_draw_is_whole_or_refused() {
        let mut buf = [0u8; 16];
        seam::arm(refusal(Errno::EntropyNotReady));
        assert_eq!(random_fill(&mut buf), Err(Errno::EntropyNotReady));
        seam::arm(8);
        assert_eq!(random_fill(&mut buf), Err(Errno::EntropyNotReady));
        let (number, args) = capture(16, || assert_eq!(random_fill(&mut buf), Ok(())));
        assert_eq!(number, NUM_RANDOM_GET);
        assert_eq!(args[2], 0, "the checked draw waits through a reseed");
    }

    #[test]
    fn only_a_clash_draws_another_private_port_id() {
        let named = tairix_abi::ipc::ProcessPorts::WindowEvent.port(5, 0);
        let mut ids = [0, named, 7, 9, 11].into_iter();
        let mut tried = alloc::vec::Vec::new();
        let bound = draw_private_port(
            || Ok(ids.next().unwrap_or(13)),
            |id| {
                tried.push(id);
                if id == 7 {
                    Err(Errno::AlreadyExists)
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(bound, Ok(9));
        assert_eq!(
            tried,
            [7, 9],
            "zero and another process's are skipped, and a clash draws again"
        );

        let mut attempts = 0;
        assert_eq!(
            draw_private_port(
                || Ok(5),
                |_| {
                    attempts += 1;
                    Err(Errno::LimitExceeded)
                }
            ),
            Err(Errno::LimitExceeded),
            "a refusal that is no clash is the answer, never retried or renamed"
        );
        assert_eq!(attempts, 1);
        assert_eq!(
            draw_private_port(|| Ok(5), |_| Err(Errno::AlreadyExists)),
            Err(Errno::AddressInUse),
            "a budget of clashes fails closed"
        );
    }

    #[test]
    fn a_wait_until_a_past_deadline_answers_without_parking() {
        let set = WaitSet(4);
        let (number, _) = capture(500, || assert_eq!(set.wait_until(500), Ok(None)));
        assert_eq!(number, NUM_CLOCK_GET, "only the clock was read");
        let (number, args) = capture(0, || assert_eq!(set.wait_until(u64::MAX), Ok(Some(0))));
        assert_eq!(number, NUM_WAITSET_WAIT);
        assert_eq!(
            args[1],
            tairix_abi::NO_TIMEOUT_NS,
            "no deadline waits without a timeout"
        );
        seam::arm(refusal(Errno::TimedOut));
        assert_eq!(set.wait_until(u64::MAX), Ok(None));
        seam::arm(refusal(Errno::NotFound));
        assert_eq!(set.wait_until(u64::MAX), Err(Errno::NotFound));
    }

    #[test]
    fn an_owned_port_and_wait_set_are_released_when_dropped() {
        let (number, args) = capture(0, || drop(PrivatePort(0x5EAD_0008)));
        assert_eq!(number, NUM_PORT_UNBIND);
        assert_eq!(args[0], 0x5EAD_0008);
        let (number, args) = capture(0, || drop(WaitSet(6)));
        assert_eq!(number, NUM_WAITSET_CLOSE);
        assert_eq!(args[0], 6);
    }

    /// The park a program with no further work runs is a futex wait with no
    /// timeout, needing no wait-set, and a refusal is handed back.
    ///
    /// Regression: it made and waited on a wait-set, which a machine short of
    /// memory refuses, leaving PID 1's boot halt to spin.
    #[test]
    fn the_resident_park_is_a_futex_wait_needing_no_wait_set() {
        seam::arm(refusal(Errno::NotImplemented));
        let ret = park_forever();
        assert_eq!(Errno::from_syscall(ret), Errno::NotImplemented);
        let (number, args) = seam::last_call().expect("the park trapped");
        assert_eq!(number, u64::from(SyscallNumber::FUTEX_WAIT.as_u16()));
        assert_eq!(args[1], 0, "the word the wait expects");
        assert_eq!(args[2], tairix_abi::NO_TIMEOUT_NS, "no timeout");
    }

    #[test]
    fn a_timed_park_is_a_futex_wait_needing_no_wait_set() {
        // The armed clock reads 5, so the park asks for the whole window; the
        // same register then answers the wait as a non-timeout, which ends it.
        let (number, args) = capture(5, || park_ns(100));
        assert_eq!(number, u64::from(SyscallNumber::FUTEX_WAIT.as_u16()));
        assert_eq!(args[1], 0, "the word the wait expects");
        assert_eq!(args[2], 100, "the whole remaining window");
        assert_eq!(args[0] % 4, 0, "a naturally aligned word");
    }

    #[test]
    fn the_release_calls_name_the_one_handle_they_release() {
        let (number, args) = capture(0, || assert_eq!(port_unbind(0x5EAD_0007), Ok(())));
        assert_eq!(number, NUM_PORT_UNBIND);
        assert_eq!(args, [0x5EAD_0007, 0, 0, 0, 0, 0]);
        let (number, args) = capture(0, || assert_eq!(waitset_close(3), Ok(())));
        assert_eq!(number, NUM_WAITSET_CLOSE);
        assert_eq!(args, [3, 0, 0, 0, 0, 0]);
        seam::arm(refusal(Errno::NotFound));
        assert_eq!(waitset_close(3), Err(Errno::NotFound));
        seam::arm(refusal(Errno::PermissionDenied));
        assert_eq!(port_unbind(3), Err(Errno::PermissionDenied));
        let (number, args) = capture(0, || assert_eq!(call_destroy(0x5EAD_0009), Ok(())));
        assert_eq!(number, NUM_CALL_DESTROY);
        assert_eq!(args, [0x5EAD_0009, 0, 0, 0, 0, 0]);
        seam::arm(refusal(Errno::NotFound));
        assert_eq!(call_destroy(4), Err(Errno::NotFound));
    }

    #[test]
    fn a_private_port_is_never_bound_unless_its_id_was_drawn() {
        // A refused draw fails closed before any bind is attempted.
        seam::arm(refusal(Errno::EntropyNotReady));
        assert_eq!(
            PrivatePort::bind(64, 4).map(|port| port.id()),
            Err(Errno::EntropyNotReady)
        );
        let (number, _) = seam::last_call().expect("the draw trapped");
        assert_eq!(number, NUM_RANDOM_GET);
        // The seam reports a full draw but writes nothing, so every id comes
        // back zero: zero is skipped, never bound, and the budget runs out.
        seam::arm(8);
        assert_eq!(
            PrivatePort::bind(64, 4).map(|port| port.id()),
            Err(Errno::AddressInUse)
        );
        let (number, _) = seam::last_call().expect("the draws trapped");
        assert_eq!(number, NUM_RANDOM_GET, "no bind was ever attempted");
    }

    #[test]
    fn the_checked_draw_takes_a_long_buffer_in_turns() {
        let turn = tairix_abi::RANDOM_REQUEST_MAX_BYTES;
        let mut buf = alloc::vec![0u8; 2 * turn];
        let second = buf[turn..].as_ptr() as usize as u64;
        let (_, args) = capture(u64::try_from(turn).expect("fits"), || {
            assert_eq!(random_fill(&mut buf), Ok(()));
        });
        assert_eq!(args[0], second, "the last turn draws the second half");
        assert_eq!(args[1], u64::try_from(turn).expect("fits"));
        assert_eq!(random_fill(&mut []), Ok(()), "nothing asked, nothing drawn");
    }

    /// The process hash key is drawn once, on demand, and never re-drawn.
    ///
    /// One test owns the whole lifecycle because the publication cell is
    /// process-global: splitting it would race. The armed seam leaves the
    /// buffer untouched, so the published key's *value* is not what is under
    /// test here — that it is drawn exactly once, and only when a caller
    /// wants it, is.
    #[test]
    fn the_process_hash_key_is_drawn_once_on_demand() {
        // A refused draw publishes nothing, so a consumer over untrusted keys
        // sees "no key" rather than a predictable one.
        seam::arm(refusal(Errno::EntropyNotReady));
        assert_eq!(hash_seed(), None);

        seam::arm(u64::try_from(tairix_hash::HashSeed::LEN).expect("fits"));
        let key = hash_seed().expect("a full draw publishes a key");

        // A second call must not trap again: arm a refusal and confirm the
        // published key still comes back.
        seam::arm(refusal(Errno::EntropyNotReady));
        assert_eq!(hash_seed(), Some(key));
    }

    #[test]
    fn random_get_surfaces_negative_errno_encoding() {
        // `EntropyNotReady` (a non-blocking draw before the RNG is seeded)
        // is encoded as the two's-complement negation; hand it back.
        let mut buf = [0u8; 8];
        let want = tairix_abi::Errno::EntropyNotReady.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(random_get(&mut buf, RandomFlags::NON_BLOCKING), Err(want));
        });
    }

    #[test]
    fn users_db_wait_marshals_the_timeout() {
        let (number, args) = capture(0, || {
            assert_eq!(users_db_wait(u64::MAX), 0);
        });
        assert_eq!(number, NUM_USERS_DB_WAIT);
        assert_eq!(args[0], u64::MAX);
        // No memory operand; the only argument is the scalar timeout.
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn ntlm_capture_and_verify_marshal_their_operands_and_answers() {
        let digest = [1u8; 32];
        let hash = [2u8; 16];
        let (number, args) = capture(1, || {
            assert_eq!(ntlm_capture(1001, &digest, &hash), Ok(true));
        });
        assert_eq!(number, NUM_NTLM_CAPTURE);
        assert_eq!(
            args,
            [
                1001,
                digest.as_ptr() as usize as u64,
                hash.as_ptr() as usize as u64,
                0,
                0,
                0
            ]
        );
        let _ = capture(0, || {
            assert_eq!(ntlm_capture(1001, &digest, &hash), Ok(false));
        });

        let request = [3u8; 40];
        let mut out = [0u8; 32];
        let (number, args) = capture(99, || {
            assert_eq!(
                ntlm_verify(&request, &mut out),
                Ok(32),
                "clamped to the buffer"
            );
        });
        assert_eq!(number, NUM_NTLM_VERIFY);
        assert_eq!(args[1], 40);
        assert_eq!(args[3], 32);
        let busy = tairix_abi::Errno::Busy.to_syscall();
        #[allow(clippy::cast_sign_loss)]
        let _ = capture(busy as u64, || {
            assert_eq!(ntlm_verify(&request, &mut out), Err(busy));
        });
    }

    #[test]
    fn users_admin_marshals_both_buffers_and_surfaces_errors() {
        let req = [1u8, 0, 9, 0];
        let mut out = [0u8; 32];
        let req_ptr = req.as_ptr() as usize as u64;
        let out_ptr = out.as_mut_ptr() as usize as u64;
        // A list response of 5 bytes comes back as the clamped count.
        let (number, args) = capture(5, || {
            assert_eq!(users_admin(&req, &mut out), Ok(5));
        });
        assert_eq!(number, NUM_USERS_ADMIN);
        assert_eq!(args[0], req_ptr);
        assert_eq!(args[1], req.len() as u64);
        assert_eq!(args[2], out_ptr);
        assert_eq!(args[3], out.len() as u64);
        assert_eq!(&args[4..], &[0, 0]);

        // A refusal surfaces the raw negative errno unchanged.
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        // The capture takes the raw register the kernel would return, which
        // for a refusal is the negated errno's bit pattern.
        #[allow(clippy::cast_sign_loss)]
        let (_, _) = capture(want as u64, || {
            assert_eq!(users_admin(&req, &mut out), Err(want));
        });

        // Defence in depth: a count past the buffer is clamped.
        let (_, _) = capture(1_000, || {
            assert_eq!(users_admin(&req, &mut out), Ok(out.len()));
        });
    }

    #[test]
    fn users_db_wait_surfaces_negative_errno_encoding() {
        // `TimedOut` is encoded as the two's-complement negation; the
        // wrapper hands that signed value back unchanged.
        let want = tairix_abi::Errno::TimedOut.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(users_db_wait(0), want);
        });
    }

    #[test]
    fn ipc_call_marshals_endpoint_and_both_buffers() {
        let request = [0xAAu8; 5];
        let mut reply = [0u8; 64];
        let (number, args) = capture(12, || {
            assert_eq!(
                ipc_call(
                    tairix_abi::driver_store::DRIVER_STORE_ENDPOINT,
                    &request,
                    &mut reply
                ),
                Ok(12)
            );
        });
        assert_eq!(number, NUM_IPC_CALL);
        assert_eq!(args[0], tairix_abi::driver_store::DRIVER_STORE_ENDPOINT);
        assert_ne!(args[1], 0); // request pointer
        assert_eq!(args[2], 5); // request len
        assert_ne!(args[3], 0); // reply pointer
        assert_eq!(args[4], 64); // reply capacity
        assert_eq!(args[5], 0);
    }

    #[test]
    fn ipc_call_clamps_an_oversized_count_to_the_reply_length() {
        let mut reply = [0u8; 8];
        let (_, _) = capture(9999, || {
            assert_eq!(ipc_call(1, &[], &mut reply), Ok(8));
        });
    }

    #[test]
    fn ipc_call_surfaces_negative_errno_encoding() {
        let mut reply = [0u8; 4];
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(ipc_call(1, &[1, 2], &mut reply), Err(want));
        });
    }

    #[test]
    fn shm_create_marshals_len_and_the_id_out_pointer() {
        let mut id = 0u64;
        let (number, args) = capture(0x4000, || {
            assert_eq!(shm_create(0x2000, &mut id), 0x4000);
        });
        assert_eq!(number, NUM_SHM_CREATE);
        assert_eq!(args[0], 0x2000); // length
        assert_eq!(args[1], core::ptr::addr_of_mut!(id) as usize as u64); // id_out
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn shm_create_surfaces_negative_errno_encoding() {
        let mut id = 0u64;
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(shm_create(0x1000, &mut id), want);
        });
    }

    #[test]
    fn shm_map_marshals_the_handle_and_the_len_out_pointer() {
        let mut len = 0u64;
        let len_ptr = core::ptr::addr_of_mut!(len) as usize as u64;
        let (number, args) = capture(0x8000, || {
            assert_eq!(shm_map(0xDEAD, &mut len), 0x8000);
        });
        assert_eq!(number, NUM_SHM_MAP);
        assert_eq!(args[0], 0xDEAD);
        assert_eq!(args[1], len_ptr);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn share_map_marshals_the_len_out_pointer_alone() {
        let mut len = 0u64;
        let len_ptr = core::ptr::addr_of_mut!(len) as usize as u64;
        let (number, args) = capture(0x9000, || {
            assert_eq!(share_map(&mut len), 0x9000);
        });
        assert_eq!(number, NUM_SHARE_MAP);
        assert_eq!(args[0], len_ptr);
        assert_eq!(&args[1..], &[0; 5]);
    }

    #[test]
    fn shm_map_from_names_the_grantor_as_a_whole_instance_and_the_bound() {
        let grantor = ProcId::from_raw([0x5A; tairix_abi::PROC_ID_LEN]);
        let mut len = 0u64;
        let len_ptr = core::ptr::addr_of_mut!(len) as usize as u64;
        let (number, args) = capture(0x9000, || {
            assert_eq!(shm_map_from(0xBEEF, grantor, 0x3000, &mut len), 0x9000);
        });
        assert_eq!(number, NUM_SHM_MAP_FROM);
        assert_eq!(args[0], 0xBEEF);
        assert_ne!(args[1], 0, "the instance is passed by address");
        assert_eq!(
            args[2],
            u64::try_from(tairix_abi::PROC_ID_LEN).expect("fits"),
            "the whole instance, never a prefix"
        );
        assert_eq!(args[3], 0x3000);
        assert_eq!(args[4], len_ptr);
        assert_eq!(args[5], 0);
    }

    #[test]
    fn shm_unmap_marshals_the_base_alone() {
        let (number, args) = capture(0, || {
            assert_eq!(shm_unmap(0x9000), 0);
        });
        assert_eq!(number, NUM_SHM_UNMAP);
        assert_eq!(args[0], 0x9000);
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn waitset_create_marshals_no_arguments() {
        let (number, args) = capture(7, || {
            assert_eq!(waitset_create(), 7);
        });
        assert_eq!(number, NUM_WAITSET_CREATE);
        assert_eq!(args, [0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn waitset_ctl_marshals_set_op_kind_id_and_token() {
        let (number, args) = capture(0, || {
            assert_eq!(
                waitset_ctl(3, WaitSetOp::Add, WaitSourceKind::Irq, 0x1234, 0xAA),
                0
            );
        });
        assert_eq!(number, NUM_WAITSET_CTL);
        assert_eq!(args[0], 3); // set handle
        assert_eq!(args[1], u64::from(WaitSetOp::Add.as_u32()));
        assert_eq!(args[2], u64::from(WaitSourceKind::Irq.as_u32()));
        assert_eq!(args[3], 0x1234); // resource id
        assert_eq!(args[4], 0xAA); // token
        assert_eq!(args[5], 0);
    }

    #[test]
    fn a_wait_marshals_its_set_timeout_and_a_token_out_pointer() {
        let (number, args) = capture(0, || {
            assert_eq!(waitset_wait(5, u64::MAX), Ok(Some(0)));
        });
        assert_eq!(number, NUM_WAITSET_WAIT);
        assert_eq!(&args[..2], &[5, u64::MAX]);
        assert_ne!(args[2], 0, "the token's out-pointer");
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn a_wait_answers_none_once_its_timeout_passes_and_any_other_refusal_as_itself() {
        capture(refusal(Errno::TimedOut), || {
            assert_eq!(waitset_wait(5, 7), Ok(None));
        });
        capture(refusal(Errno::NotFound), || {
            assert_eq!(waitset_wait(5, 7), Err(Errno::NotFound));
        });
        capture(1, || {
            assert_eq!(
                waitset_wait(5, 7),
                Err(Errno::NotImplemented),
                "an answer outside the contract is no wake"
            );
        });
    }

    #[test]
    fn a_call_refused_at_its_post_is_never_awaited() {
        let mut reply = [0u8; 8];
        let (number, args) = capture(refusal(Errno::PermissionDenied), || {
            assert_eq!(
                call_within(9, b"request", &mut reply, 250),
                Err(Errno::PermissionDenied)
            );
        });
        assert_eq!(number, NUM_CALL_POST, "nothing after the refused post");
        assert_eq!((args[0], args[4]), (9, 250));
    }

    #[test]
    fn a_posted_call_is_awaited_on_its_endpoint() {
        let mut reply = [0u8; 8];
        let (number, args) = capture(3, || {
            assert_eq!(call_within(9, b"request", &mut reply, 250), Ok(3));
        });
        assert_eq!(number, NUM_CALL_AWAIT);
        assert_eq!(args[0], 9);
        assert_eq!(args[3], 8, "the whole reply buffer is offered");
    }

    #[test]
    fn an_await_marshals_its_call_and_surfaces_what_ended_it() {
        let mut reply = [0u8; 8];
        for ended in [Errno::TimedOut, Errno::NotFound, Errno::Interrupted] {
            let (number, args) = capture(refusal(ended), || {
                assert_eq!(call_await(9, 4, &mut reply), Err(ended));
            });
            assert_eq!(number, NUM_CALL_AWAIT, "{ended:?}");
            assert_eq!((args[0], args[1]), (9, 4));
            assert_eq!(&args[4..], &[0, 0]);
        }
    }

    #[test]
    fn fs_open_marshals_path_flags_and_returns_the_descriptor() {
        let path = b"/System/Logs/boot";
        let flags = OpenFlags::READ.union(OpenFlags::WRITE);
        let (number, args) = capture(4, || {
            assert_eq!(fs_open(path, flags, 0), 4);
        });
        assert_eq!(number, NUM_FS_OPEN);
        assert_eq!(
            args[0],
            u64::from(FD_CWD),
            "a path alone starts from the working directory"
        );
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], u64::from(flags.bits()));
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn fs_open_carries_a_creations_mode_in_its_fifth_register() {
        let flags = OpenFlags::WRITE.union(OpenFlags::CREATE);
        let (number, args) = capture(4, || {
            assert_eq!(fs_open(b"/Users/me/new", flags, 0o640), 4);
        });
        assert_eq!(number, NUM_FS_OPEN);
        assert_eq!(args[3], u64::from(flags.bits()));
        assert_eq!(args[4], 0o640);
        assert_eq!(args[5], 0);
    }

    #[test]
    fn fs_open_surfaces_negative_errno_encoding() {
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(fs_open(b"/x", OpenFlags::READ, 0), want);
        });
    }

    /// A node is created only where its mode is named, so an open asking to
    /// create reaches no kernel.
    #[test]
    fn file_open_refuses_a_create_before_any_call() {
        let refused = Errno::OutOfRange.to_syscall();
        seam::no_trap(|| {
            let flags = OpenFlags::WRITE.union(OpenFlags::CREATE);
            assert_eq!(File::open(b"/f", flags).map(drop), Err(refused));
            assert_eq!(File::open(b"sys:null", flags).map(drop), Err(refused));
        });
    }

    #[test]
    fn file_create_names_its_mode_and_opens_a_reference_as_itself() {
        let (number, args) = capture(4, || {
            let file = File::create(b"/Users/me/new", OpenFlags::WRITE, 0o600)
                .expect("armed create must succeed");
            core::mem::forget(file);
        });
        assert_eq!(number, NUM_FS_OPEN);
        let flags = OpenFlags::from_bits(u32::try_from(args[3]).expect("flag bits fit u32"))
            .expect("a legal flag combination");
        assert!(flags.contains(OpenFlags::WRITE.union(OpenFlags::CREATE)));
        assert_eq!(args[4], 0o600);
        let (number, _) = capture(5, || {
            let file = File::create(b"sys:null", OpenFlags::WRITE, 0o600)
                .expect("armed create must succeed");
            core::mem::forget(file);
        });
        assert_eq!(number, NUM_RESOURCE_OPEN, "a reference already exists");
    }

    #[test]
    fn umask_sets_only_permission_bits_and_answers_the_mask_it_replaced() {
        let (number, args) = capture(0o022, || assert_eq!(umask(0o7077), 0o022));
        assert_eq!(number, NUM_FS_UMASK);
        assert_eq!(args[0], 0o077, "only the permission bits are a mask's");
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn umask_get_asks_without_changing_and_a_garbled_answer_grants_nothing() {
        let (number, args) = capture(0o027, || assert_eq!(umask_get(), 0o027));
        assert_eq!(number, NUM_FS_UMASK);
        assert_eq!(args[0], u64::from(tairix_abi::fs::FS_UMASK_QUERY));
        seam::arm(refusal(Errno::OutOfRange));
        assert_eq!(umask_get(), 0o777);
        seam::arm(0o1000);
        assert_eq!(umask_get(), 0o777);
    }

    #[test]
    fn resource_open_marshals_reference_flags_and_returns_the_descriptor() {
        let reference = b"sys:random";
        let flags = OpenFlags::READ;
        let (number, args) = capture(5, || {
            assert_eq!(resource_open(reference, flags), 5);
        });
        assert_eq!(number, NUM_RESOURCE_OPEN);
        assert_eq!(args[0], reference.as_ptr() as usize as u64);
        assert_eq!(args[1], reference.len() as u64);
        assert_eq!(args[2], u64::from(flags.bits()));
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn resource_open_surfaces_negative_errno_encoding() {
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(resource_open(b"sys:nope", OpenFlags::READ), want);
        });
    }

    // --- File::open routing (the one shared spelling rule) -----------------
    //
    // `File::open` is the one open-by-name path every first-party program
    // uses, so the routing between the filesystem and the kernel's resource
    // resolver is asserted here — never re-tested (or re-implemented) per
    // tool. Each opened handle is forgotten inside the capture closure so
    // its drop's `fs_close` trap cannot overwrite the recorded open; the
    // seam holds no real descriptor to leak.

    #[test]
    fn file_open_routes_paths_to_fs_open() {
        // Absolute, dot-escaped, alias-form (`:` followed by `/`), and
        // unregistered-prefix spellings are all filesystem paths; a file
        // whose name contains `:` stays reachable as `./name`.
        for path in [
            b"/Users/root/notes".as_slice(),
            b"./sys:random".as_slice(),
            b"sys:/x".as_slice(),
            b"home:file".as_slice(),
        ] {
            let (number, args) = capture(4, || {
                let file = File::open(path, OpenFlags::READ).expect("armed open must succeed");
                core::mem::forget(file);
            });
            assert_eq!(number, NUM_FS_OPEN, "{path:?} must be a filesystem open");
            assert_eq!(args[1], path.as_ptr() as usize as u64);
            assert_eq!(args[2], path.len() as u64);
        }
    }

    #[test]
    fn file_open_routes_a_reference_to_resource_open() {
        let reference = b"sys:random";
        let (number, args) = capture(5, || {
            let file = File::open(reference, OpenFlags::READ).expect("armed open must succeed");
            assert_eq!(file.fd(), 5);
            core::mem::forget(file);
        });
        assert_eq!(number, NUM_RESOURCE_OPEN);
        assert_eq!(args[0], reference.as_ptr() as usize as u64);
        assert_eq!(args[1], reference.len() as u64);
        assert_eq!(args[2], u64::from(OpenFlags::READ.bits()));
    }

    #[test]
    fn file_open_never_retries_a_malformed_reference_as_a_path() {
        // A registered-namespace spelling that is not a well-formed
        // reference still goes to the resource resolver, whose refusal
        // stands — a typo can never fall back to a filesystem lookup.
        // The kernel maps a malformed reference to `OutOfRange`.
        let want = tairix_abi::Errno::OutOfRange.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (number, _) = capture(neg, || {
            assert_eq!(File::open(b"sys:null@", OpenFlags::READ).unwrap_err(), want);
        });
        assert_eq!(number, NUM_RESOURCE_OPEN);
    }

    #[test]
    fn file_open_treats_a_non_utf8_name_as_a_path() {
        // A reference is UTF-8 by construction; raw bytes are a path.
        let path = b"sys:\xffrandom";
        let (number, _) = capture(4, || {
            let file = File::open(path, OpenFlags::READ).expect("armed open must succeed");
            core::mem::forget(file);
        });
        assert_eq!(number, NUM_FS_OPEN);
    }

    #[test]
    fn fs_close_marshals_the_descriptor() {
        let (number, args) = capture(0, || {
            assert_eq!(fs_close(7), 0);
        });
        assert_eq!(number, NUM_FS_CLOSE);
        assert_eq!(args[0], 7);
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn fs_read_marshals_fd_offset_pointer_and_len() {
        let mut buf = [0u8; 16];
        let ptr = buf.as_mut_ptr() as usize as u64;
        let (number, args) = capture(16, || {
            assert_eq!(fs_read(4, 0x1000, &mut buf), Ok(16));
        });
        assert_eq!(number, NUM_FS_READ);
        assert_eq!(args[0], 4);
        assert_eq!(args[1], 0x1000);
        assert_eq!(args[2], ptr);
        assert_eq!(args[3], 16);
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn fs_read_clamps_an_oversized_count_to_the_buffer_length() {
        let mut buf = [0u8; 8];
        let (_, _) = capture(9999, || {
            assert_eq!(fs_read(4, 0, &mut buf), Ok(8));
        });
    }

    #[test]
    fn fs_read_surfaces_negative_errno_encoding() {
        let mut buf = [0u8; 4];
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(fs_read(4, 0, &mut buf), Err(want));
        });
    }

    #[test]
    fn fs_write_marshals_fd_offset_pointer_and_len() {
        let data = *b"record\n";
        let (number, args) = capture(7, || {
            assert_eq!(fs_write(5, 0x20, &data), Ok(7));
        });
        assert_eq!(number, NUM_FS_WRITE);
        assert_eq!(args[0], 5);
        assert_eq!(args[1], 0x20);
        assert_eq!(args[2], data.as_ptr() as usize as u64);
        assert_eq!(args[3], data.len() as u64);
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn fs_readdir_marshals_fd_pointer_len_and_start() {
        let mut buf = [0u8; 64];
        let ptr = buf.as_mut_ptr() as usize as u64;
        let (number, args) = capture(20, || {
            assert_eq!(fs_readdir(6, &mut buf, ReaddirFrom::Start), Ok(20));
        });
        assert_eq!(number, NUM_FS_READDIR);
        assert_eq!(args[0], 6);
        assert_eq!(args[1], ptr);
        assert_eq!(args[2], 64);
        assert_eq!(args[3], u64::from(ReaddirFrom::Start.as_u32()));
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn fs_watch_marshals_fd_and_latency() {
        let (number, args) = capture(0, || {
            assert_eq!(fs_watch(9, 250_000_000), Ok(()));
        });
        assert_eq!(number, NUM_FS_WATCH);
        assert_eq!(args, [9, 250_000_000, 0, 0, 0, 0]);
        let want = tairix_abi::Errno::AlreadyExists.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(fs_watch(9, 0), Err(want));
        });
    }

    #[test]
    fn fs_watch_read_marshals_fd_pointer_and_len() {
        let mut buf = [0u8; 512];
        let ptr = buf.as_mut_ptr() as usize as u64;
        let (number, args) = capture(8, || {
            assert_eq!(fs_watch_read(7, &mut buf), Ok(8));
        });
        assert_eq!(number, NUM_FS_WATCH_READ);
        assert_eq!(args, [7, ptr, 512, 0, 0, 0]);
    }

    #[test]
    fn fs_readdir_surfaces_buffer_too_small() {
        let mut buf = [0u8; 4];
        let want = tairix_abi::Errno::BufferTooSmall.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(fs_readdir(6, &mut buf, ReaddirFrom::Next), Err(want));
        });
    }

    #[test]
    fn fs_stat_raw_marshals_fd_pointer_and_len() {
        let mut buf = [0u8; FileStat::WIRE_LEN];
        let ptr = buf.as_mut_ptr() as usize as u64;
        let (number, args) = capture(FileStat::WIRE_LEN as u64, || {
            assert_eq!(fs_stat_raw(4, &mut buf), Ok(FileStat::WIRE_LEN));
        });
        assert_eq!(number, NUM_FS_STAT);
        assert_eq!(args[0], 4);
        assert_eq!(args[1], ptr);
        assert_eq!(args[2], FileStat::WIRE_LEN as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn fs_truncate_marshals_fd_and_size() {
        let (number, args) = capture(0, || {
            assert_eq!(fs_truncate(4, 0x4000), 0);
        });
        assert_eq!(number, NUM_FS_TRUNCATE);
        assert_eq!(args[0], 4);
        assert_eq!(args[1], 0x4000);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn fs_sync_marshals_the_descriptor() {
        let (number, args) = capture(0, || {
            assert_eq!(fs_sync(4), 0);
        });
        assert_eq!(number, NUM_FS_SYNC);
        assert_eq!(args[0], 4);
        assert_eq!(&args[1..], &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn fs_mkdir_marshals_path_pointer_len_and_mode() {
        let path = b"/System/Logs/runtime";
        let (number, args) = capture(0, || {
            assert_eq!(fs_mkdir(path, 0o750), 0);
        });
        assert_eq!(number, NUM_FS_MKDIR);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], 0o750);
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn fs_unlink_marshals_path_pointer_and_len() {
        let path = b"/System/Logs/old";
        let (number, args) = capture(0, || {
            assert_eq!(fs_unlink(path, UnlinkFlags::empty()), 0);
        });
        assert_eq!(number, NUM_FS_UNLINK);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(&args[3..], &[0, 0, 0], "no flags, and no expectation");
    }

    #[test]
    fn fs_set_mode_marshals_path_and_mode() {
        let path = b"/Users/me/notes.txt";
        let (number, args) = capture(0, || {
            assert_eq!(fs_set_mode(path, 0o640), 0);
        });
        assert_eq!(number, NUM_FS_SET_MODE);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], 0o640);
        assert_eq!(&args[4..], &[0, 0], "a final link followed");
    }

    #[test]
    fn fs_set_owner_marshals_path_uid_and_gid() {
        let path = b"/Users/me/notes.txt";
        let (number, args) = capture(0, || {
            assert_eq!(fs_set_owner(path, 1000, tairix_abi::FS_OWNER_UNCHANGED), 0);
        });
        assert_eq!(number, NUM_FS_SET_OWNER);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], 1000);
        assert_eq!(args[4], u64::from(tairix_abi::FS_OWNER_UNCHANGED));
        assert_eq!(args[5], 0, "a final link followed");
    }

    #[test]
    fn fs_attr_calls_marshal_the_descriptor_key_and_buffers() {
        let key = b"user.comment";
        let mut out = [0u8; 16];

        let (number, args) = capture(0, || {
            assert_eq!(fs_attr_get(5, key, &mut out), 0);
        });
        assert_eq!(number, NUM_FS_ATTR_GET);
        assert_eq!(args[0], 5);
        assert_eq!(args[1], key.as_ptr() as usize as u64);
        assert_eq!(args[2], key.len() as u64);
        assert_eq!(args[3], out.as_ptr() as usize as u64);
        assert_eq!(args[4], out.len() as u64);
        assert_eq!(args[5], 0);

        let value = b"hi";
        let (number, args) = capture(0, || {
            assert_eq!(fs_attr_set(5, key, value), 0);
        });
        assert_eq!(number, NUM_FS_ATTR_SET);
        assert_eq!(args[0], 5);
        assert_eq!(args[3], value.as_ptr() as usize as u64);
        assert_eq!(args[4], value.len() as u64);

        let (number, args) = capture(0, || {
            assert_eq!(fs_attr_list(5, 3, &mut out), 0);
        });
        assert_eq!(number, NUM_FS_ATTR_LIST);
        assert_eq!(args[0], 5);
        assert_eq!(args[1], 3);
        assert_eq!(args[2], out.as_ptr() as usize as u64);
        assert_eq!(args[3], out.len() as u64);
        assert_eq!(&args[4..], &[0, 0]);

        let (number, args) = capture(0, || {
            assert_eq!(fs_attr_remove(5, key), 0);
        });
        assert_eq!(number, NUM_FS_ATTR_REMOVE);
        assert_eq!(args[0], 5);
        assert_eq!(args[1], key.as_ptr() as usize as u64);
        assert_eq!(args[2], key.len() as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    /// A handle's attribute writes reach the node it holds, by descriptor.
    #[test]
    fn a_handles_attribute_writes_name_its_descriptor() {
        let file = File { fd: 8 };
        let (number, args) = capture(0, || {
            assert_eq!(file.attr_set(b"user.k", b"v"), Ok(()));
        });
        assert_eq!((number, args[0]), (NUM_FS_ATTR_SET, 8));
        let (number, args) = capture(refusal(Errno::NoData), || {
            assert_eq!(file.attr_remove(b"user.k"), Err(Errno::NoData.to_syscall()));
        });
        assert_eq!((number, args[0]), (NUM_FS_ATTR_REMOVE, 8));
        core::mem::forget(file);
    }

    #[test]
    fn fs_unlink_marshals_the_directory_flag() {
        let path = b"/Users/me/empty";
        let (number, args) = capture(0, || {
            assert_eq!(fs_unlink(path, UnlinkFlags::DIRECTORY), 0);
        });
        assert_eq!(number, NUM_FS_UNLINK);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], u64::from(UnlinkFlags::DIRECTORY.bits()));
        assert_eq!(&args[4..], &[0, 0]);
    }

    #[test]
    fn fs_rename_marshals_two_path_records_and_the_flags() {
        let (number, args) = capture(0, || {
            assert_eq!(
                fs_rename(
                    b"/System/Logs/old",
                    b"/System/Logs/new",
                    RenameFlags::NO_REPLACE
                ),
                0
            );
        });
        assert_eq!(number, NUM_FS_RENAME);
        // Each path travels in a `PathAt` record freed when the call returns
        // (the seam records only the registers); the record's layout is the
        // ABI codec's contract, its spelling here `path_at`'s test.
        assert_ne!(args[0], 0);
        assert_ne!(args[1], 0);
        assert_ne!(args[0], args[1]);
        assert_eq!(args[2], u64::from(RenameFlags::NO_REPLACE.bits()));
        assert_eq!(&args[3..], &[0, 0, 0], "no expectation");
    }

    /// A `PathAt` record spells the directory, the length and the address, in
    /// that order, little-endian.
    #[test]
    fn a_path_record_spells_its_directory_length_and_address() {
        let path = b"notes";
        let record = path_at(7, path).expect("a short path fits");
        assert_eq!(record[..4], 7u32.to_le_bytes());
        assert_eq!(record[4..8], 5u32.to_le_bytes());
        assert_eq!(record[8..], (path.as_ptr() as usize as u64).to_le_bytes());
    }

    #[test]
    fn fs_symlink_marshals_the_target_then_the_link() {
        let target = b"../real/name";
        let link = b"/Users/me/alias";
        let (number, args) = capture(0, || {
            assert_eq!(fs_symlink(target, link), 0);
        });
        assert_eq!(number, NUM_FS_SYMLINK);
        assert_eq!(args[0], target.as_ptr() as usize as u64);
        assert_eq!(args[1], target.len() as u64);
        assert_eq!(args[2], u64::from(FD_CWD));
        assert_eq!(args[3], link.as_ptr() as usize as u64);
        assert_eq!(args[4], link.len() as u64);
        assert_eq!(args[5], 0);
    }

    #[test]
    fn fs_readlink_marshals_the_path_then_the_output_buffer() {
        let path = b"/Users/me/alias";
        let mut out = [0u8; 32];
        let out_ptr = out.as_ptr() as usize as u64;
        let (number, args) = capture(12, || {
            assert_eq!(fs_readlink(path, &mut out), 12);
        });
        assert_eq!(number, NUM_FS_READLINK);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], out_ptr);
        assert_eq!(args[4], 32);
        assert_eq!(args[5], 0);
    }

    #[test]
    fn fs_realpath_marshals_the_path_the_buffer_and_the_mode() {
        let path = b"/Users/me/alias";
        let mut out = [0u8; 64];
        for mode in [
            tairix_abi::RealpathMode::Existing,
            tairix_abi::RealpathMode::Final,
            tairix_abi::RealpathMode::Missing,
        ] {
            let (number, args) = capture(9, || {
                assert_eq!(fs_realpath(path, &mut out, mode), 9);
            });
            assert_eq!(number, NUM_FS_REALPATH);
            assert_eq!(args[0], u64::from(FD_CWD));
            assert_eq!(args[1], path.as_ptr() as usize as u64);
            assert_eq!(args[2], path.len() as u64);
            assert_eq!(args[3], out.as_ptr() as usize as u64);
            assert_eq!(args[4], out.len() as u64);
            assert_eq!(args[5], u64::from(mode.as_u32()));
        }
    }

    #[test]
    fn fs_realpath_surfaces_negative_errno_encoding() {
        // A prefix of a canonical path names a different node, so an
        // undersized buffer is refused whole rather than truncated.
        let want = tairix_abi::Errno::BufferTooSmall.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let mut out = [0u8; 1];
        let (_, _) = capture(neg, || {
            assert_eq!(
                fs_realpath(
                    b"/Users/me/alias",
                    &mut out,
                    tairix_abi::RealpathMode::Existing
                ),
                want
            );
        });
    }

    #[test]
    fn fs_readlink_surfaces_negative_errno_encoding() {
        // An undersized buffer is refused whole, never truncated.
        let want = tairix_abi::Errno::BufferTooSmall.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let mut out = [0u8; 1];
        let (_, _) = capture(neg, || {
            assert_eq!(fs_readlink(b"/Users/me/alias", &mut out), want);
        });
    }

    #[test]
    fn fs_chdir_marshals_path_pointer_and_len() {
        let path = b"/Users/bob/Documents";
        let (number, args) = capture(0, || {
            assert_eq!(fs_chdir(path), 0);
        });
        assert_eq!(number, NUM_FS_CHDIR);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(&args[3..], &[0, 0, 0]);
    }

    #[test]
    fn fs_chdir_surfaces_negative_errno_encoding() {
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(fs_chdir(b"/nope"), want);
        });
    }

    #[test]
    fn fs_getcwd_marshals_buffer_pointer_and_len() {
        let mut buf = [0u8; 64];
        let ptr = buf.as_mut_ptr() as usize as u64;
        let (number, args) = capture(11, || {
            assert_eq!(fs_getcwd(&mut buf), Ok(11));
        });
        assert_eq!(number, NUM_FS_GETCWD);
        assert_eq!(args[0], ptr);
        assert_eq!(args[1], 64);
        assert_eq!(&args[2..], &[0, 0, 0, 0]);
    }

    #[test]
    fn fs_getcwd_surfaces_buffer_too_small() {
        let mut buf = [0u8; 2];
        let want = tairix_abi::Errno::BufferTooSmall.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (_, _) = capture(neg, || {
            assert_eq!(fs_getcwd(&mut buf), Err(want));
        });
    }

    #[test]
    fn file_open_returns_the_handle_and_drop_closes_it() {
        seam::arm(4);
        let file = File::open(b"/System/Logs/boot", OpenFlags::READ).expect("open succeeds");
        assert_eq!(file.fd(), 4);
        // Dropping the handle releases the descriptor through `fs_close`.
        drop(file);
        let (number, args) = seam::last_call().expect("drop issues a close");
        assert_eq!(number, NUM_FS_CLOSE);
        assert_eq!(args[0], 4);
    }

    #[test]
    fn file_open_surfaces_the_negative_errno() {
        let want = tairix_abi::Errno::NotFound.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        seam::arm(neg);
        assert_eq!(File::open(b"/missing", OpenFlags::READ).err(), Some(want));
    }

    #[test]
    fn file_read_at_issues_a_single_call_for_a_small_buffer() {
        let file = File { fd: 9 };
        let mut buf = [0u8; 8];
        seam::arm(8);
        assert_eq!(file.read_at(0x80, &mut buf), Ok(8));
        let (number, args) = seam::last_call().expect("a read was issued");
        assert_eq!(number, NUM_FS_READ);
        assert_eq!(args[0], 9);
        assert_eq!(args[1], 0x80);
        assert_eq!(args[3], 8);
        core::mem::forget(file);
    }

    #[test]
    fn file_stat_decodes_the_record() {
        let stat = FileStat {
            kind: tairix_abi::FileKind::Regular,
            acl: false,
            nlink: 1,
            size: 1234,
            allocated: 4096,
            mode: 0o644,
            uid: 1000,
            gid: 1000,
            id: tairix_abi::FileId::NONE,
            times: tairix_abi::NodeTimes::default(),
            content_gen: 0,
        };
        let mut wire = [0u8; FileStat::WIRE_LEN];
        stat.encode(&mut wire).expect("encode");
        // Arm the seam to report the encoded record by pointing the kernel's
        // copy-out at the test's buffer is not possible here (the host seam
        // records, it does not write), so prove the short-record guard instead.
        let file = File { fd: 9 };
        seam::arm(0); // a zero-length stat result trips the short-record guard
        let want = tairix_abi::Errno::BufferTooSmall.to_syscall();
        assert_eq!(file.stat(), Err(want));
        core::mem::forget(file);
    }

    #[test]
    fn create_requests_write_create_truncate_with_its_mode() {
        let want = tairix_abi::Errno::NotImplemented.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (number, args) = capture(neg, || {
            assert_eq!(create(b"/System/Logs/seg", 0o640).err(), Some(want));
        });
        assert_eq!(number, NUM_FS_OPEN);
        let flags = OpenFlags::from_bits(u32::try_from(args[3]).expect("flag bits fit u32"))
            .expect("create requests a legal flag combination");
        assert!(flags.contains(OpenFlags::WRITE));
        assert!(flags.contains(OpenFlags::CREATE));
        assert!(flags.contains(OpenFlags::TRUNCATE));
        assert_eq!(args[4], 0o640);
    }

    #[test]
    fn create_new_requests_an_exclusive_unfollowed_create_with_its_mode() {
        let (number, args) = capture(refusal(Errno::AlreadyExists), || {
            assert!(create_new(b"/System/Logs/seg", 0o600).is_err());
        });
        assert_eq!(number, NUM_FS_OPEN);
        let flags = OpenFlags::from_bits(u32::try_from(args[3]).expect("flag bits fit u32"))
            .expect("create_new requests a legal flag combination");
        assert!(flags.contains(
            OpenFlags::WRITE
                .union(OpenFlags::CREATE)
                .union(OpenFlags::EXCLUSIVE)
                .union(OpenFlags::NO_FOLLOW)
        ));
        assert_eq!(args[4], 0o600);
    }

    #[test]
    fn dir_open_requests_the_directory_flag_from_the_working_directory() {
        let want = tairix_abi::Errno::NotImplemented.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (number, args) = capture(neg, || {
            assert_eq!(Dir::open(b"/System/Logs").map(|_| ()), Err(want));
        });
        assert_eq!(number, NUM_FS_OPEN);
        assert_eq!(args[0], u64::from(FD_CWD));
        let flags = OpenFlags::from_bits(u32::try_from(args[3]).expect("flag bits fit u32"))
            .expect("Dir::open requests a legal flag combination");
        assert!(flags.contains(OpenFlags::DIRECTORY));
    }

    /// The flags an `fs_open` trap carried.
    fn open_flags(args: &[u64; 6]) -> OpenFlags {
        OpenFlags::from_bits(u32::try_from(args[3]).expect("flag bits fit u32"))
            .expect("a legal flag combination")
    }

    #[test]
    fn a_directory_made_is_answered_open() {
        let (number, args) = capture(5, || {
            let made = Dir::create(b"/Users/me/new", 0o700).expect("armed create succeeds");
            assert_eq!(made.fd(), 5);
            core::mem::forget(made);
        });
        assert_eq!(number, NUM_FS_OPEN);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(
            open_flags(&args),
            OpenFlags::CREATE
                .union(OpenFlags::DIRECTORY)
                .union(OpenFlags::EXCLUSIVE),
            "made exclusively, with no read or write access"
        );
        assert_eq!(args[4], 0o700);

        let parent = Dir {
            file: File { fd: 3 },
        };
        let (number, args) = capture(6, || {
            let made = parent
                .make_dir(b"child", 0o755)
                .expect("armed create succeeds");
            core::mem::forget(made);
        });
        assert_eq!(number, NUM_FS_OPEN);
        assert_eq!(args[0], 3, "a relative name is made in the directory held");
        assert_eq!(args[4], 0o755);
        core::mem::forget(parent);
    }

    #[test]
    fn a_directorys_relative_opens_start_from_it() {
        let dir = Dir {
            file: File { fd: 7 },
        };
        let name = b"notes";
        let (number, args) = capture(8, || {
            let file = dir
                .open_file(name, OpenFlags::READ)
                .expect("armed open succeeds");
            core::mem::forget(file);
        });
        assert_eq!(number, NUM_FS_OPEN);
        assert_eq!(args[0], 7);
        assert_eq!(args[1], name.as_ptr() as usize as u64);
        assert_eq!(args[2], name.len() as u64);
        assert_eq!(args[3], u64::from(OpenFlags::READ.bits()));

        let (_, args) = capture(9, || {
            let file = dir
                .create_file(name, OpenFlags::WRITE, 0o600)
                .expect("armed create succeeds");
            core::mem::forget(file);
        });
        assert_eq!(args[0], 7);
        assert!(open_flags(&args).contains(OpenFlags::CREATE));
        assert_eq!(args[4], 0o600);

        let (_, args) = capture(10, || {
            let sub = dir.open_dir(b"sub").expect("armed open succeeds");
            core::mem::forget(sub);
        });
        assert_eq!(args[0], 7);
        assert!(open_flags(&args).contains(OpenFlags::DIRECTORY));
        assert!(
            open_flags(&args).contains(OpenFlags::NO_FOLLOW),
            "a child directory is never opened through a link"
        );

        // A node is created only where its mode is named, and a directory
        // only as one.
        seam::no_trap(|| {
            let flags = OpenFlags::WRITE.union(OpenFlags::CREATE);
            assert_eq!(
                dir.open_file(name, flags).map(drop),
                Err(Errno::OutOfRange.to_syscall())
            );
            let flags = OpenFlags::DIRECTORY.union(OpenFlags::EXCLUSIVE);
            assert_eq!(
                dir.create_file(name, flags, 0o700).map(drop),
                Err(Errno::OutOfRange.to_syscall())
            );
        });
        core::mem::forget(dir);
    }

    /// A descriptor's own node is reached through `EMPTY_PATH` and an empty
    /// path, which names no memory.
    #[test]
    fn a_descriptor_reaches_its_own_node_through_an_empty_path() {
        let empty = u64::from(AtFlags::EMPTY_PATH.bits());
        let file = File { fd: 9 };
        let (number, args) = capture(0, || assert_eq!(file.set_mode(0o640), Ok(())));
        assert_eq!(number, NUM_FS_SET_MODE);
        assert_eq!(args, [9, 0, 0, 0o640, empty, 0]);

        let (number, args) = capture(0, || assert_eq!(file.set_owner(1000, 100), Ok(())));
        assert_eq!(number, NUM_FS_SET_OWNER);
        assert_eq!(args, [9, 0, 0, 1000, 100, empty]);

        let now = TimesChange {
            accessed: tairix_abi::StampChange::Now,
            ..TimesChange::default()
        };
        let (number, args) = capture(1, || {
            assert_eq!(file.set_times(&now), Ok(TimesKept::Nearest));
        });
        assert_eq!(number, NUM_FS_SET_TIMES);
        assert_eq!(
            (args[0], args[1], args[2], args[4], args[5]),
            (9, 0, 0, TimesChange::WIRE_LEN as u64, empty)
        );
        let (_, _) = capture(2, || {
            assert_eq!(
                file.set_times(&now),
                Err(Errno::OutOfRange.to_syscall()),
                "a word naming no answer is refused"
            );
        });

        let read = u64::from(Access::READ.bits());
        let (number, args) = capture(0, || assert_eq!(file.access(Access::READ), Ok(())));
        assert_eq!(number, NUM_FS_ACCESS);
        assert_eq!(args, [9, 0, 0, read, empty, 0]);

        let dir = Dir {
            file: File { fd: 4 },
        };
        let (number, args) = capture(0, || assert_eq!(dir.chdir(), Ok(())));
        assert_eq!(number, NUM_FS_CHDIR);
        assert_eq!(args, [4, 0, 0, empty, 0, 0]);

        let (number, args) = capture(refusal(Errno::PermissionDenied), || {
            assert_eq!(
                dir.set_mode_at(&[], 0o700, AtFlags::EMPTY_PATH),
                Err(Errno::PermissionDenied.to_syscall())
            );
        });
        assert_eq!(number, NUM_FS_SET_MODE);
        assert_eq!(args, [4, 0, 0, 0o700, empty, 0]);
        core::mem::forget(file);
        core::mem::forget(dir);
    }

    /// An empty operand of a call that takes no null still names its address:
    /// a slice's is never null, and the kernel reads no byte of it.
    #[test]
    fn an_empty_operand_is_never_sent_as_null() {
        let (number, args) = capture(0, || assert_eq!(fs_attr_set(9, b"user.k", b""), 0));
        assert_eq!(number, NUM_FS_ATTR_SET);
        assert_ne!(args[3], 0, "the empty value has an address");
        assert_eq!(args[4], 0);
        let (_, args) = capture(0, || {
            let _ = fs_set_mode_at(9, b"", 0o640, AtFlags::empty());
        });
        assert_ne!(args[1], 0, "without EMPTY_PATH an empty path is a path");
    }

    #[test]
    fn access_marshals_the_path_the_want_and_the_flags() {
        let path = b"/Users/me/ro";
        let (number, args) = capture(0, || {
            assert_eq!(access(path, Access::WRITE, AtFlags::NO_FOLLOW), Ok(()));
        });
        assert_eq!(number, NUM_FS_ACCESS);
        assert_eq!(args[0], u64::from(FD_CWD));
        assert_eq!(args[1], path.as_ptr() as usize as u64);
        assert_eq!(args[2], path.len() as u64);
        assert_eq!(args[3], u64::from(Access::WRITE.bits()));
        assert_eq!(args[4], u64::from(AtFlags::NO_FOLLOW.bits()));
        assert_eq!(args[5], 0);

        let (_, _) = capture(refusal(Errno::PermissionDenied), || {
            assert_eq!(
                access(path, Access::WRITE, AtFlags::NO_FOLLOW),
                Err(Errno::PermissionDenied.to_syscall())
            );
        });

        let dir = Dir {
            file: File { fd: 3 },
        };
        let (number, args) = capture(0, || {
            assert_eq!(dir.access(b"x", Access::empty(), AtFlags::empty()), Ok(()));
        });
        assert_eq!(number, NUM_FS_ACCESS);
        assert_eq!(args[0], 3);
        assert_eq!(args[3], 0, "an empty want asks only that the node exists");
        core::mem::forget(dir);
    }

    #[test]
    fn a_directorys_name_calls_start_from_it() {
        let dir = Dir {
            file: File { fd: 5 },
        };
        let other = Dir {
            file: File { fd: 6 },
        };

        let (number, args) = capture(0, || assert_eq!(dir.mkdir(b"sub", 0o750), Ok(())));
        assert_eq!(number, NUM_FS_MKDIR);
        assert_eq!((args[0], args[3]), (5, 0o750));

        let target = b"../real";
        let link = b"alias";
        let (number, args) = capture(0, || assert_eq!(dir.symlink(target, link), Ok(())));
        assert_eq!(number, NUM_FS_SYMLINK);
        assert_eq!(args[0], target.as_ptr() as usize as u64);
        assert_eq!(args[2], 5);
        assert_eq!(args[3], link.as_ptr() as usize as u64);

        let (number, args) = capture(0, || {
            assert_eq!(dir.link(b"a", &other, b"b", LinkFlags::FOLLOW), Ok(()));
        });
        assert_eq!(number, NUM_FS_LINK);
        assert!(args[0] != 0 && args[1] != 0);
        assert_eq!(args[2], u64::from(LinkFlags::FOLLOW.bits()));

        let no_follow = u64::from(AtFlags::NO_FOLLOW.bits());
        let (number, args) = capture(0, || {
            assert_eq!(dir.set_mode_at(b"l", 0o600, AtFlags::NO_FOLLOW), Ok(()));
        });
        assert_eq!(number, NUM_FS_SET_MODE);
        assert_eq!((args[0], args[3], args[4]), (5, 0o600, no_follow));

        let (number, args) = capture(0, || {
            assert_eq!(dir.set_owner_at(b"l", 1, 2, AtFlags::NO_FOLLOW), Ok(()));
        });
        assert_eq!(number, NUM_FS_SET_OWNER);
        assert_eq!((args[0], args[3], args[4], args[5]), (5, 1, 2, no_follow));

        let (number, args) = capture(refusal(Errno::OutOfRange), || {
            assert_eq!(dir.readlink(b"l"), Err(Errno::OutOfRange));
        });
        assert_eq!(number, NUM_FS_READLINK);
        assert_eq!(args[0], 5);
        core::mem::forget(dir);
        core::mem::forget(other);
    }

    /// An expectation travels by address, and only when the caller names one.
    #[test]
    fn an_expectation_travels_only_when_named() {
        let dir = Dir {
            file: File { fd: 5 },
        };
        let other = Dir {
            file: File { fd: 6 },
        };
        let expect = NodeExpect::of_node(tairix_abi::FileId {
            volume: [3; 16],
            node: 7,
        });

        let (number, args) = capture(0, || {
            assert_eq!(
                dir.unlink(b"f", UnlinkFlags::EXPECT_NODE, Some(&expect)),
                Ok(())
            );
        });
        assert_eq!(number, NUM_FS_UNLINK);
        assert_eq!(args[0], 5);
        assert_eq!(args[3], u64::from(UnlinkFlags::EXPECT_NODE.bits()));
        assert_ne!(args[4], 0, "the record's address");

        let (_, args) = capture(0, || {
            assert_eq!(dir.unlink(b"f", UnlinkFlags::empty(), None), Ok(()));
        });
        assert_eq!(args[4], 0, "no expectation, no address");

        let (number, args) = capture(refusal(Errno::Stale), || {
            assert_eq!(
                dir.rename(b"a", &other, b"b", RenameFlags::EXPECT_NODE, Some(&expect)),
                Err(Errno::Stale.to_syscall())
            );
        });
        assert_eq!(number, NUM_FS_RENAME);
        assert_eq!(args[2], u64::from(RenameFlags::EXPECT_NODE.bits()));
        assert_ne!(args[3], 0, "the record's address");
        core::mem::forget(dir);
        core::mem::forget(other);
    }

    #[test]
    fn a_document_is_whole_text_and_nothing_there_is_not_an_error() {
        use tairix_abi::Errno;

        let raw = Errno::to_syscall;
        assert_eq!(super::document_of(Err(raw(Errno::NotFound)), 8), Ok(None));
        assert_eq!(
            super::document_of(Err(raw(Errno::PermissionDenied)), 8),
            Err(Errno::PermissionDenied)
        );
        assert_eq!(
            super::document_of(Ok(b"a = b\n".to_vec()), 8),
            Ok(Some(alloc::string::String::from("a = b\n")))
        );
        assert_eq!(
            super::document_of(Ok(b"123456789".to_vec()), 8),
            Err(Errno::LengthOutOfRange),
            "one byte past the ceiling proves the document over-long"
        );
        assert_eq!(
            super::document_of(Ok(alloc::vec![0xFF]), 8),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn read_fd_to_end_stages_a_whole_chunk_per_syscall() {
        // A descriptor that states no size (the stat is refused here) still
        // reads a whole growth step per syscall: staging a kilobyte at a time
        // cost one syscall per kilobyte, thousands of them for a wallpaper
        // master. The transfer length asked for is what decides that.
        let want = tairix_abi::Errno::NotImplemented.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (number, args) = capture(neg, || {
            assert_eq!(read_fd_to_end(7, 8 * 1024 * 1024).err(), Some(want));
        });
        assert_eq!(number, NUM_FS_READ);
        assert_eq!(args[0], 7);
        assert_eq!(args[1], 0, "the first read starts at the file's own start");
        assert_eq!(
            args[3],
            u64::try_from(FILE_STREAM_CHUNK).expect("the chunk fits u64")
        );
    }

    #[test]
    fn read_fd_to_end_answers_empty_at_end_of_file() {
        seam::arm(0);
        assert_eq!(read_fd_to_end(3, 4096), Ok(alloc::vec::Vec::new()));
    }

    /// A file for [`read_to_end_from`]: its bytes, and every read's
    /// `(offset, length asked)`.
    struct FakeFile {
        bytes: alloc::vec::Vec<u8>,
        reads: alloc::vec::Vec<(u64, usize)>,
    }

    impl FakeFile {
        /// A file whose byte at `at` is `at % 251`, so a misplaced copy shows,
        /// copied in a period at a time: miri interprets a per-byte fill.
        fn of(len: usize) -> Self {
            let period: alloc::vec::Vec<u8> = (0..=250).collect();
            let mut bytes = alloc::vec::Vec::with_capacity(len);
            while bytes.len() < len {
                let take = period.len().min(len - bytes.len());
                bytes.extend_from_slice(&period[..take]);
            }
            Self {
                bytes,
                reads: alloc::vec::Vec::new(),
            }
        }

        fn read(&mut self, stated: Option<u64>, cap: usize) -> Result<alloc::vec::Vec<u8>, i64> {
            let Self { bytes, reads } = self;
            read_to_end_from(stated, cap, |offset, buf| {
                reads.push((offset, buf.len()));
                let from = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let taken = buf.len().min(bytes.len() - from);
                buf[..taken].copy_from_slice(&bytes[from..from + taken]);
                Ok(taken)
            })
        }
    }

    fn stated(file: &FakeFile) -> Option<u64> {
        u64::try_from(file.bytes.len()).ok()
    }

    #[test]
    fn a_stated_size_is_read_in_whole_transfers_into_one_reservation() {
        let io_max = tairix_abi::fs::FS_IO_MAX;
        let mut file = FakeFile::of(2 * io_max + 1000);
        let got = file.read(stated(&file), 8 * io_max).expect("a read");
        assert_eq!(got, file.bytes);
        assert_eq!(
            got.capacity(),
            file.bytes.len() + 1,
            "the answer grew past its one reservation"
        );
        let at = |offset: usize| u64::try_from(offset).expect("an offset fits u64");
        assert_eq!(
            file.reads,
            [
                (0, io_max),
                (at(io_max), io_max),
                (at(2 * io_max), 1001),
                (at(file.bytes.len()), 1),
            ],
            "each read must ask for all it can, then prove end-of-file"
        );
    }

    #[test]
    fn an_empty_file_costs_one_read() {
        let mut file = FakeFile::of(0);
        assert_eq!(file.read(Some(0), 4096), Ok(alloc::vec::Vec::new()));
        assert_eq!(file.reads, [(0, 1)]);
    }

    #[test]
    fn a_file_longer_than_it_stated_is_still_read_to_its_end() {
        let mut file = FakeFile::of(3 * FILE_STREAM_CHUNK + 7);
        let got = file.read(Some(10), usize::MAX).expect("a read");
        assert_eq!(got, file.bytes, "the stated size truncated the answer");
    }

    /// Growth doubled through `try_reserve`, so a file one byte past a large
    /// cap reserved twice the cap just to read the byte proving it oversize.
    #[test]
    fn growth_never_reserves_past_the_limit() {
        let cap = 3 * FILE_STREAM_CHUNK + 5;
        let mut file = FakeFile::of(8 * FILE_STREAM_CHUNK);
        let got = file.read(None, cap).expect("a read");
        assert_eq!(got.len(), cap + 1, "one byte past the cap");
        assert!(got.capacity() <= cap + 1, "reserved {}", got.capacity());
        let mut grown = FakeFile::of(8 * FILE_STREAM_CHUNK);
        let longer = grown
            .read(Some(6 * FILE_STREAM_CHUNK as u64), cap)
            .expect("a read");
        assert!(
            longer.capacity() <= cap + 1,
            "reserved {}",
            longer.capacity()
        );
    }

    /// A reader answering a little at a time still yields the whole file, each
    /// read picking up where the last stopped.
    #[test]
    fn short_reads_are_stitched_into_the_whole_file() {
        let bytes = FakeFile::of(3 * FILE_STREAM_CHUNK + 11).bytes;
        let mut reads = alloc::vec::Vec::new();
        let got = read_to_end_from(None, usize::MAX, |offset, buf| {
            reads.push(offset);
            let from = usize::try_from(offset).expect("small").min(bytes.len());
            let taken = buf.len().min(4096).min(bytes.len() - from);
            buf[..taken].copy_from_slice(&bytes[from..from + taken]);
            Ok(taken)
        })
        .expect("a read");
        assert_eq!(got, bytes);
        assert!(reads.windows(2).all(|pair| pair[1] - pair[0] <= 4096));
    }

    /// A reader claiming more than it was handed is refused rather than its
    /// claim kept as data.
    #[test]
    fn a_read_reporting_more_than_it_was_handed_is_refused() {
        let over = read_to_end_from(Some(8), 64, |_, buf| Ok(buf.len() + 1));
        assert_eq!(over, Err(tairix_abi::Errno::OutOfRange.to_syscall()));
    }

    /// The stated size is a hint: one too large to reserve starts small and
    /// the read still ends on end-of-file, rather than failing a file that
    /// fits.
    #[test]
    fn an_unreservable_hint_starts_small_and_still_reads_the_file() {
        let mut file = FakeFile::of(100);
        let got = file.read(Some(u64::MAX), usize::MAX).expect("a read");
        assert_eq!(got, file.bytes);
        assert_eq!(file.reads.first(), Some(&(0, FILE_STREAM_CHUNK)));
    }

    #[test]
    fn a_file_shorter_than_it_stated_ends_at_its_end() {
        let mut file = FakeFile::of(10);
        let got = file.read(Some(4096), usize::MAX).expect("a read");
        assert_eq!(got, file.bytes);
    }

    #[test]
    fn an_unstated_size_is_read_to_its_end_in_growing_steps() {
        let mut file = FakeFile::of(5 * FILE_STREAM_CHUNK + 3);
        let got = file.read(None, usize::MAX).expect("a read");
        assert_eq!(got, file.bytes);
        assert_eq!(file.reads.first(), Some(&(0, FILE_STREAM_CHUNK)));
    }

    #[test]
    fn the_answer_stops_one_byte_past_the_cap() {
        // One byte past the cap is all that tells an oversize document from
        // one that exactly fits, and no read may ask for more than that.
        for stated_len in [Some(1000), None] {
            let mut file = FakeFile::of(1000);
            let got = file.read(stated_len, 100).expect("a read");
            assert_eq!(got, file.bytes[..101], "stated {stated_len:?}");
            let asked: usize = file.reads.iter().map(|(_, len)| len).sum();
            assert_eq!(asked, 101, "a read ran past the cap ({stated_len:?})");
        }
        let mut exact = FakeFile::of(100);
        assert_eq!(exact.read(stated(&exact), 100).expect("a read").len(), 100);
    }

    #[test]
    fn a_read_refusal_part_way_surfaces_unchanged() {
        let refused = tairix_abi::Errno::PermissionDenied.to_syscall();
        let mut offsets = alloc::vec::Vec::new();
        let got = read_to_end_from(Some(64 * 1024), usize::MAX, |offset, buf| {
            offsets.push(offset);
            if offsets.len() == 1 {
                Ok(buf.len().min(4096))
            } else {
                Err(refused)
            }
        });
        assert_eq!(got, Err(refused));
        assert_eq!(offsets, [0, 4096], "the refusal came part way through");
    }

    #[test]
    fn a_path_read_whole_closes_its_descriptor_and_a_refused_open_reads_nothing() {
        // Every trap answers 7: the open is descriptor 7 and each read seven
        // bytes, so the read stops one byte past the cap and the last trap is
        // the close of that descriptor.
        seam::arm(7);
        assert_eq!(
            read_path_to_end(b"/System/Settings/x", 16).map(|bytes| bytes.len()),
            Ok(17)
        );
        let (number, args) = seam::last_call().expect("a trap");
        assert_eq!((number, args[0]), (NUM_FS_CLOSE, 7));

        let refused = tairix_abi::Errno::NotFound.to_syscall();
        let (number, _) = capture(u64::from_ne_bytes(refused.to_ne_bytes()), || {
            assert_eq!(read_path_to_end(b"/System/x", 16), Err(refused));
        });
        assert_eq!(number, NUM_FS_OPEN, "nothing is read after a refused open");
    }

    #[test]
    fn an_adopted_descriptor_closes_when_its_handle_drops() {
        let (number, args) = capture(0, || drop(File::adopt(STDIN)));
        assert_eq!((number, args[0]), (NUM_FS_CLOSE, u64::from(STDIN)));
    }

    #[test]
    fn read_fd_to_end_surfaces_the_read_refusal_unchanged() {
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        seam::arm(u64::from_ne_bytes(want.to_ne_bytes()));
        assert_eq!(read_fd_to_end(3, 4096).err(), Some(want));
    }

    /// A reader serving `listing` in batches of whole records of at most
    /// `batch` bytes, recording the starts it was asked for.
    fn batch_reader<'a>(
        listing: &'a [u8],
        record: usize,
        starts: &'a mut alloc::vec::Vec<ReaddirFrom>,
    ) -> impl FnMut(&mut [u8], ReaddirFrom) -> Result<usize, i64> + 'a {
        let mut at = 0usize;
        move |buf, from| {
            starts.push(from);
            if from == ReaddirFrom::Start {
                at = 0;
            }
            let room = buf.len() / record * record;
            let take = room.min(listing.len() - at);
            buf[..take].copy_from_slice(&listing[at..at + take]);
            at += take;
            Ok(take)
        }
    }

    #[test]
    fn read_batches_reads_a_short_listing_in_one_call() {
        let mut starts = alloc::vec::Vec::new();
        let got = read_batches(usize::MAX, batch_reader(b"abcdef", 3, &mut starts)).expect("lists");
        assert_eq!(got, b"abcdef");
        assert_eq!(
            starts,
            [ReaddirFrom::Start],
            "room left over ends the listing"
        );
    }

    #[test]
    fn read_batches_joins_full_batches_until_one_leaves_room() {
        let record = READDIR_BATCH_MAX / 4;
        let listing: alloc::vec::Vec<u8> = (0..9 * record).map(|i| i.to_le_bytes()[0]).collect();
        let mut starts = alloc::vec::Vec::new();
        let got =
            read_batches(usize::MAX, batch_reader(&listing, record, &mut starts)).expect("lists");
        assert_eq!(got, listing);
        assert_eq!(
            starts,
            [ReaddirFrom::Start, ReaddirFrom::Next, ReaddirFrom::Next],
            "two full batches, then a partial one that ends it"
        );
    }

    #[test]
    fn read_batches_surfaces_a_refusal_unchanged() {
        let denied = tairix_abi::Errno::PermissionDenied.to_syscall();
        assert_eq!(read_batches(usize::MAX, |_, _| Err(denied)), Err(denied));
    }

    #[test]
    fn read_batches_refuses_an_over_reporting_reader() {
        let want = tairix_abi::Errno::OutOfRange.to_syscall();
        assert_eq!(
            read_batches(usize::MAX, |buf, _| Ok(buf.len() + 1)),
            Err(want)
        );
    }

    #[test]
    fn stream_batches_hands_a_short_listing_over_in_one_call() {
        let mut starts = alloc::vec::Vec::new();
        let mut buf = alloc::vec![0u8; READDIR_BATCH_MAX];
        let mut seen = alloc::vec::Vec::new();
        stream_batches(&mut buf, batch_reader(b"abcdef", 3, &mut starts), |batch| {
            seen.extend_from_slice(batch);
            core::ops::ControlFlow::Continue(())
        })
        .expect("lists");
        assert_eq!(seen, b"abcdef");
        assert_eq!(starts, [ReaddirFrom::Start], "room left over ends it");
    }

    #[test]
    fn stream_batches_reuses_its_buffer_until_a_batch_leaves_room() {
        let record = READDIR_BATCH_MAX / 4;
        let listing: alloc::vec::Vec<u8> = (0..9 * record).map(|i| i.to_le_bytes()[0]).collect();
        let mut starts = alloc::vec::Vec::new();
        let mut buf = alloc::vec![0u8; READDIR_BATCH_MAX];
        let mut seen = alloc::vec::Vec::new();
        stream_batches(
            &mut buf,
            batch_reader(&listing, record, &mut starts),
            |batch| {
                seen.extend_from_slice(batch);
                core::ops::ControlFlow::Continue(())
            },
        )
        .expect("lists");
        assert_eq!(seen, listing);
        assert_eq!(
            starts,
            [ReaddirFrom::Start, ReaddirFrom::Next, ReaddirFrom::Next],
            "two full batches, then a partial one that ends it"
        );
    }

    #[test]
    fn stream_batches_reads_nothing_more_once_each_breaks() {
        let record = READDIR_BATCH_MAX / 4;
        let listing = alloc::vec![7u8; 9 * record];
        let mut starts = alloc::vec::Vec::new();
        let mut buf = alloc::vec![0u8; READDIR_BATCH_MAX];
        stream_batches(
            &mut buf,
            batch_reader(&listing, record, &mut starts),
            |_| core::ops::ControlFlow::Break(()),
        )
        .expect("lists");
        assert_eq!(starts, [ReaddirFrom::Start]);
    }

    #[test]
    fn stream_batches_ends_at_an_empty_batch_whatever_its_buffer() {
        let mut calls = 0;
        let mut buf = [0u8; 8];
        stream_batches(
            &mut buf,
            |_, _| {
                calls += 1;
                Ok(0)
            },
            |_| core::ops::ControlFlow::Continue(()),
        )
        .expect("lists");
        assert_eq!(
            calls, 1,
            "a buffer shorter than a record still sees the end"
        );
    }

    #[test]
    fn stream_batches_surfaces_a_refusal_unchanged() {
        let denied = tairix_abi::Errno::PermissionDenied.to_syscall();
        let mut buf = [0u8; 8];
        assert_eq!(
            stream_batches(
                &mut buf,
                |_, _| Err(denied),
                |_| core::ops::ControlFlow::Continue(())
            ),
            Err(denied)
        );
    }

    #[test]
    fn stream_batches_refuses_an_over_reporting_reader() {
        let want = tairix_abi::Errno::OutOfRange.to_syscall();
        let mut buf = [0u8; 8];
        assert_eq!(
            stream_batches(
                &mut buf,
                |buf, _| Ok(buf.len() + 1),
                |_| core::ops::ControlFlow::Continue(())
            ),
            Err(want)
        );
    }

    #[test]
    fn read_batches_refuses_a_listing_past_its_bound() {
        let record = READDIR_BATCH_MAX / 4;
        let listing = alloc::vec![7u8; 9 * record];
        let mut starts = alloc::vec::Vec::new();
        let want = tairix_abi::Errno::LimitExceeded.to_syscall();
        assert_eq!(
            read_batches(5 * record, batch_reader(&listing, record, &mut starts)),
            Err(want)
        );
        assert_eq!(
            starts.len(),
            2,
            "it stops at the batch that passes the bound"
        );
    }

    #[test]
    fn read_dir_all_propagates_the_open_refusal() {
        let want = tairix_abi::Errno::PermissionDenied.to_syscall();
        let neg = u64::from_ne_bytes(want.to_ne_bytes());
        let (number, _) = capture(neg, || {
            assert_eq!(read_dir_all(b"/System/Security").err(), Some(want));
        });
        assert_eq!(number, NUM_FS_OPEN);
    }
}
