//! The device tree the production boot read the board from.

use tairix_kernel::unlock_service::{boot_tree as handed_over, take_boot};

/// The device tree the boot read the board from, as the bytes its own header
/// bounds, or `None` where the boot read none.
#[must_use]
pub fn boot_tree() -> Option<&'static [u8]> {
    let recorded = usize::try_from(take_boot().dtb).ok()?;
    // SAFETY: the boot recorded the tree it read the board from, or none,
    // and a recorded tree stays mapped and unmodified for the kernel's life.
    unsafe { handed_over(core::ptr::with_exposed_provenance::<u8>(recorded)) }.ok()
}
