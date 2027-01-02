//! The CPUs and RAM the SMP, physical-map and `WinterSun` client verticals'
//! runs give a kernel: a guest's build describes them in its tree or sizes its
//! run by them, and the runner starts the machine with them, so the two cannot
//! drift.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The CPUs the aarch64 IPI run starts, the boot CPU among them.
pub const IPI_CPUS: u32 = 4;

/// The CPUs a TLB-shootdown run starts: its handshake serves one secondary.
pub const TLB_CPUS: u32 = 2;

/// The CPUs the scheduler stress requires.
pub const STRESS_CPUS: u32 = 4;

/// The RAM a physical-map run gives, in mebibytes: enough that RAM spans
/// gigapages above the one holding the kernel image.
pub const PHYSMAP_RAM_MIB: u32 = 3072;

/// The RAM a run gives whose client draws its window with a GPU, in mebibytes: the board's
/// default leaves the desktop, the client's scene and a full screen's frames too near the
/// pressure at which caches stop admitting.
pub const GPU_CLIENT_RAM_MIB: u32 = WINTERSUN_CLIENT_RAM_MIB;

/// The RAM the `WinterSun` client run gives, in mebibytes.
///
/// The reference scene draws exactly or exits, and its material cache admits
/// nothing from moderate pressure (a tenth of RAM free) on. On the board's
/// default 256 MiB the desktop and the scene's fullscreen and restored frames
/// leave about 26 MiB free at their peak, 3 MiB above that band, so whether a
/// run kept its scene turned on how those frames' allocations overlapped. At
/// 512 MiB the same frames peak over 150 MiB clear of it.
pub const WINTERSUN_CLIENT_RAM_MIB: u32 = 512;
