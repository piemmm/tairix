//! The riscv64 `virt` board.

use core::num::NonZeroU16;
use core::panic::PanicInfo;

pub use tairix_arch_riscv64::irqmask::PortIrqControl as Interrupts;
pub use tairix_arch_riscv64::SERIAL_SINK;

/// What the boot trampoline hands `kernel_main`.
#[derive(Clone, Copy, Debug)]
pub struct Boot {
    /// `a0`, the hart SBI started.
    pub hartid: u64,
    /// `a1`, the device tree's physical address.
    pub dtb: u64,
}

pub(crate) fn exit_success() -> ! {
    tairix_arch_riscv64::qemu_exit::exit_success()
}

pub(crate) fn park() -> ! {
    tairix_arch_riscv64::halt_current_hart()
}

pub(crate) fn exit_failure(code: NonZeroU16) -> ! {
    tairix_arch_riscv64::qemu_exit::exit_failure(code)
}

/// Write `bytes` to the console as they are.
pub fn write_console(bytes: &[u8]) {
    let _ = tairix_arch_riscv64::serial::write_console_bytes(bytes);
}

/// Whether the current hart has supervisor interrupt taking masked:
/// `sstatus.SIE` clear.
#[must_use]
pub fn interrupts_masked() -> bool {
    let sstatus: u64;
    // SAFETY: reading `sstatus` in S-mode has no side effect.
    unsafe {
        core::arch::asm!("csrr {}, sstatus", out(reg) sstatus, options(nomem, nostack, preserves_flags));
    }
    sstatus & (1 << 1) == 0
}

/// The physical address of `virt`: the kernel image and heap are
/// identity-mapped.
#[must_use]
pub fn frame_phys(virt: u64) -> u64 {
    virt
}

#[doc(hidden)]
pub fn __serial_panic(info: &PanicInfo<'_>) -> ! {
    tairix_arch_riscv64::handle_panic_via_serial(info)
}

#[doc(hidden)]
#[macro_export]
macro_rules! __port_entry {
    ($run:path) => {
        /// The boot trampoline's entry.
        #[no_mangle]
        pub extern "C" fn kernel_main(hartid: u64, dtb: u64) -> ! {
            $run($crate::Boot { hartid, dtb })
        }
    };
}

/// The arena goes in the layout's NOLOAD `.heap` section, outside the range
/// the boot stub zeroes: the allocator needs no zeroed backing.
#[doc(hidden)]
#[macro_export]
macro_rules! __port_heap {
    ($bytes:expr) => {
        #[link_section = ".heap"]
        static HEAP: $crate::__kalloc::Arena<{ $bytes }> = $crate::__kalloc::Arena::ZERO;

        // SAFETY: the arena outlives the binary and the allocator is its only
        // user.
        #[global_allocator]
        static ALLOCATOR: $crate::__kalloc::FreeListAllocator =
            unsafe { $crate::__kalloc::FreeListAllocator::new(HEAP.as_mut_ptr(), $bytes) };
    };
}
