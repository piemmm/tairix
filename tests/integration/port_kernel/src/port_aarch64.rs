//! The aarch64 `virt` board.

use core::num::NonZeroU16;
use core::panic::PanicInfo;

pub use tairix_arch_aarch64::irqmask::PortIrqControl as Interrupts;
pub use tairix_arch_aarch64::SERIAL_SINK;

/// What a vertical takes from the boot trampoline: nothing it reads, for
/// QEMU's `-kernel` hands `kernel_main` no tree and a vertical reads the one
/// its build embedded.
#[derive(Clone, Copy, Debug)]
pub struct Boot;

pub(crate) fn exit_success() -> ! {
    tairix_arch_aarch64::qemu_exit::exit_success()
}

pub(crate) fn exit_failure(code: NonZeroU16) -> ! {
    tairix_arch_aarch64::qemu_exit::exit_failure(code)
}

pub(crate) fn park() -> ! {
    tairix_arch_aarch64::halt_current_cpu()
}

/// Write `bytes` to the console as they are.
pub fn write_console(bytes: &[u8]) {
    let _ = tairix_arch_aarch64::serial::write_console_bytes(bytes);
}

/// Whether the current CPU has interrupt taking masked: `DAIF.I`.
#[must_use]
pub fn interrupts_masked() -> bool {
    let daif: u64;
    // SAFETY: reading `DAIF` at EL1 has no side effect.
    unsafe {
        core::arch::asm!("mrs {}, DAIF", out(reg) daif, options(nomem, nostack, preserves_flags));
    }
    daif & (1 << 7) != 0
}

/// The physical address of `virt`, an address in the kernel image or heap.
#[must_use]
pub fn frame_phys(virt: u64) -> u64 {
    tairix_arch_aarch64::paging::image_phys(virt)
}

#[doc(hidden)]
pub fn __serial_panic(info: &PanicInfo<'_>) -> ! {
    tairix_arch_aarch64::handle_panic_via_serial(info)
}

#[doc(hidden)]
#[macro_export]
macro_rules! __port_entry {
    ($run:path) => {
        /// The boot trampoline's entry.
        ///
        /// # Safety
        ///
        /// Called once, by the trampoline on the boot CPU.
        #[no_mangle]
        pub unsafe extern "C" fn kernel_main(_tree: u64) -> ! {
            $run($crate::Boot)
        }
    };
}
