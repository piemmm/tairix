//! The device tree the production boot read the board from.

use tairix_kernel::unlock_service::take_boot;

/// The device tree the boot read the board from, as the bytes its own header
/// bounds, or `None` where the boot read none.
#[must_use]
pub fn boot_tree() -> Option<&'static [u8]> {
    take_boot().dtb
}
