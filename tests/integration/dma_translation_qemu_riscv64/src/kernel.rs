//! The production riscv64 boot on `virt` behind its RISC-V IOMMU or a
//! virtio-iommu (`plans/IOMMU.md` IOM16, IOM17), the kernel every binary of
//! this crate is: the keyboard and mouse are virtio-pci functions
//! `iommu_platform=on` on the ECAM host the unit fronts, so the key the
//! runner injects reaches the arbiter only through the keyboard's domain.

use tairix_itest_boot_chassis::Level;
use tairix_itest_translation_witness::TranslationWitness;
use tairix_kernel::hwtree_store::HW_TREE_SOURCE;

// Debug: the runner injects the key on the driver's audited `irq_bind`, a
// Debug record.
tairix_itest_boot_chassis::observed_kernel!(
    TranslationWitness = TranslationWitness::new(crate::RUN, &HW_TREE_SOURCE),
    Level::Debug
);
