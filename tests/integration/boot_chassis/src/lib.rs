//! The production boot a QEMU vertical observes.
//!
//! `observed_kernel!` is such a vertical's whole kernel: the board's own boot
//! pipeline, run unchanged, its log and audit streams each written to a sink
//! that hands the vertical's [`Witness`] every record with the stream it came
//! on — a pure judgement over what the system recorded that passes or fails
//! the run — and replays it to the console, so the transcript holds the whole
//! boot. A witness on a device-tree board reads the tree the boot read
//! through `boot_tree`.
//!
//! A witness is host-testable; the kernel half is freestanding-only, so the
//! host documents no item of it.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

mod witness;
pub use tairix_log::Level;
pub use witness::{NoFailure, Stream, Unjudged, Verdict, Witness};

#[cfg(freestanding)]
mod observe;
#[cfg(freestanding)]
pub use observe::Observed;

#[cfg(freestanding)]
mod tree;
#[cfg(freestanding)]
pub use tree::boot_tree;

#[cfg(itest_aarch64)]
mod port_aarch64;
#[cfg(itest_riscv64)]
mod port_riscv64;
#[cfg(itest_x86_64)]
mod port_x86_64;

#[cfg(freestanding)]
#[doc(hidden)]
pub use {tairix_itest_port_kernel as __port_kernel, tairix_kernel as __kernel};

/// The kernel of a vertical observing the production boot: the boot heap, the
/// kernel-core panic bridge, and the board's boot entry running the boot
/// pipeline with a witness of type `W` judging every record — `init`, or the
/// type's `const fn new()` when no `= init` is given. Records below `level`
/// (`Level::Info` when omitted) are never emitted.
///
/// The heap is the global allocator `ALLOCATOR`, which `init` may borrow, and
/// the witness is the static `WITNESS`, which code the boot runs for the
/// vertical may reach. The expansion also defines `HEAP`, `LOG`, `AUDIT` and
/// the `panic` handler, and on aarch64 `DTB_BLOB`, from the `dtb_fixture.rs`
/// the crate's build script emits; a crate defines none of those names
/// itself.
///
/// The full form also names, each optional and in this order: the tree an
/// aarch64 boot reads in place of the one its build embedded as
/// `dtb_fixture.rs` (`tree:`), the hardware-tree source an aarch64 boot
/// serves in place of the production store's (`hw_tree:`), the PID 1 spawn
/// seam an x86_64 boot installs in place of the production one
/// (`init_spawn:`), and a function run before the boot begins (`before:`). A
/// key the board's boot does not take does not compile.
#[cfg(freestanding)]
#[macro_export]
macro_rules! observed_kernel {
    (
        witness: $witness:ty = $init:expr,
        level: $level:expr
        $(, tree: $tree:expr)?
        $(, hw_tree: $hw_tree:expr)?
        $(, init_spawn: $init_spawn:expr)?
        $(, before: $before:path)?
        $(,)?
    ) => {
        $crate::__port_kernel::heap!($crate::__port_kernel::BOOT_HEAP_BYTES);

        #[panic_handler]
        fn panic(info: &::core::panic::PanicInfo<'_>) -> ! {
            $crate::__kernel::handle_panic_via_kernel_core(info)
        }

        static WITNESS: $witness = $init;
        static LOG: $crate::Observed<$witness> = $crate::Observed::log(&WITNESS);
        static AUDIT: $crate::Observed<$witness> = $crate::Observed::audit(&WITNESS);

        $crate::__boot_entry!(
            &LOG,
            &AUDIT,
            $level,
            [$($tree)?],
            [$($hw_tree)?],
            [$($init_spawn)?],
            [$($before)?]
        );
    };
    ($witness:ty = $init:expr, $level:expr) => {
        $crate::observed_kernel! { witness: $witness = $init, level: $level }
    };
    ($witness:ty = $init:expr) => {
        $crate::observed_kernel! { witness: $witness = $init, level: $crate::Level::Info }
    };
    ($witness:ty, $level:expr) => {
        $crate::observed_kernel! { witness: $witness = <$witness>::new(), level: $level }
    };
    ($witness:ty) => {
        $crate::observed_kernel! { witness: $witness = <$witness>::new(), level: $crate::Level::Info }
    };
}
