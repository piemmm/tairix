//! The virtio verticals, on every port, over the production boot: once it
//! completes, the port provisions the device a vertical names — a PCI
//! function the boot's probe published, or a `virtio,mmio` slot of the device
//! tree the boot read — binds and arms its interrupt on the production table,
//! loads the signed driver through the production load gate, reloads it, has
//! the reloaded driver drive the device through the vertical's tail, and
//! unloads it.
//!
//! A vertical's kernel is one `virtio_kernel!` naming one of the verticals
//! here; its build script emits the signed driver image as `rxe_fixture.rs`.
//!
//! Every item is freestanding-only, so a host build compiles the crate empty
//! and these name no item the host documents.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod scenario;
#[cfg(freestanding)]
pub use scenario::{Scenario, Step, Vertical};

#[cfg(freestanding)]
mod tails;
#[cfg(freestanding)]
pub use tails::{AES_CBC, ARXFS_VOLUME, BLOCK, FAT32_VOLUME, KEYPRESS, POINTER_BUTTON, USERS_DB};

#[cfg(freestanding)]
mod unlock;
#[cfg(freestanding)]
pub use unlock::ROOT_UNLOCK;

#[cfg(itest_x86_64)]
mod pci;
#[cfg(itest_x86_64)]
use pci as port;

#[cfg(any(itest_aarch64, itest_riscv64))]
mod mmio;
#[cfg(any(itest_aarch64, itest_riscv64))]
use mmio as port;

#[cfg(itest_aarch64)]
mod board_aarch64;
#[cfg(itest_aarch64)]
use board_aarch64 as board;

#[cfg(itest_riscv64)]
mod board_riscv64;
#[cfg(itest_riscv64)]
use board_riscv64 as board;

#[cfg(freestanding)]
#[doc(hidden)]
pub use {tairix_itest_boot_chassis as __boot_chassis, tairix_itest_driver_gate::SignedImage};

/// The kernel of a virtio vertical: the production boot, its `BootCompleted`
/// running `$vertical` with the signed driver image the crate's build emitted
/// as `rxe_fixture.rs`.
#[cfg(freestanding)]
#[macro_export]
macro_rules! virtio_kernel {
    ($vertical:expr) => {
        include!(concat!(env!("OUT_DIR"), "/rxe_fixture.rs"));

        $crate::__boot_chassis::observed_kernel! {
            witness: $crate::Scenario = $crate::Scenario::new(
                $vertical,
                $crate::SignedImage {
                    image: RXE_IMAGE,
                    signer: TRUSTED_SIGNER_PUBKEY,
                    table_hash: SYSCALL_TABLE_HASH,
                },
            ),
            level: $crate::__boot_chassis::Level::Info,
        }
    };
}
