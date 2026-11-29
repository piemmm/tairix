//! QEMU vertical: 3D work against QEMU's Venus GPU (`plans/GPU.md`
//! GP5.2–GP5.6).
//!
//! The production boot discovers QEMU's OpenGL virtio GPU, with Venus, blob
//! resources and a host-visible region, as a virtio-PCI function on a `q35`
//! board, and `devmgr` autoloads the Venus check
//! (`tests/integration/venus_check_program`) in the display driver's place.
//! The check makes a Venus context and two host blobs, reads back through a
//! blob's second mapping what its first wrote, submits a fenced stream, lets
//! it all go, and holds the driver's Venus backend to the software device
//! with `gpucheck`'s work. The board has no DMA translation unit, so the
//! kernel serves the GPU's channel. PASS is the check's own verdict.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel;

#[cfg(itest_x86_64)]
tairix_itest_boot_chassis::observed_kernel! {
    witness: kernel::GpuVerdict = kernel::GpuVerdict::new(true),
    level: tairix_itest_boot_chassis::Level::Info,
}

#[cfg(not(itest_x86_64))]
fn main() {}
