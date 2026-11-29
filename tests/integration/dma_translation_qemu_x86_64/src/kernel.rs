//! The production x86_64 boot on `q35` behind a translation unit, the kernel
//! every binary of this crate is (`plans/IOMMU.md` MI0, MI2, MI3): every virtio
//! function is `iommu_platform=on` and the keyboard sits behind a PCIe-to-PCI
//! bridge, so its DMA arrives under the bridge's alias (IOM8) and the key the
//! runner injects reaches the arbiter only through the unit.

use tairix_itest_boot_chassis::Level;
use tairix_itest_translation_witness::TranslationWitness;
use tairix_kernel::hwtree_store::HW_TREE_SOURCE;

// Debug: the runner injects the key on the driver's audited `irq_bind`, a
// Debug record.
tairix_itest_boot_chassis::observed_kernel!(
    TranslationWitness = TranslationWitness::new(crate::RUN, &HW_TREE_SOURCE),
    Level::Debug
);
