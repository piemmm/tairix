//! The production kernel's own checks of itself once booted.

use tairix_itest_port_kernel::SERIAL_SINK;
use tairix_kalloc::FreeListAllocator;

use crate::{KernelChecks, Step};

/// The production kernel, over the heap its boot grows.
pub struct Production {
    heap: &'static FreeListAllocator,
}

impl Production {
    /// The kernel booted over `heap`.
    #[must_use]
    pub const fn new(heap: &'static FreeListAllocator) -> Self {
        Self { heap }
    }
}

impl KernelChecks for Production {
    fn booted(&self) -> Result<(), Step> {
        // The boot proved the remap window exists: grow a region into it and
        // reach every page of it.
        tairix_test_kheap_growth::verify(self.heap, &SERIAL_SINK).map_err(|_| Step::HeapGrowth)?;
        // An empty slot leaves a fault only the port's bare report: no
        // registers, no backtrace.
        if tairix_arch_api::fault::fault_handler().is_none() {
            return Err(Step::FaultHandler);
        }
        Ok(())
    }
}
