//! The x86_64 PC.

use core::num::NonZeroU16;
use core::panic::PanicInfo;

pub use tairix_arch_x86_64::irqmask::PortIrqControl as Interrupts;
pub use tairix_arch_x86_64::serial::SERIAL_SINK;

/// What the boot trampoline hands `kernel_main`: the boot information's
/// address.
#[derive(Clone, Copy, Debug)]
pub struct Boot {
    boot_info: u64,
}

impl Boot {
    /// The address the trampoline handed `kernel_main`.
    ///
    /// # Safety
    ///
    /// `boot_info` is the verbatim address the arch crate's boot trampoline
    /// received, and nothing writes the record or a table it leads to.
    #[doc(hidden)]
    #[must_use]
    pub const unsafe fn from_trampoline(boot_info: u64) -> Self {
        Self { boot_info }
    }

    /// The boot information's address, as the trampoline received it.
    #[must_use]
    pub const fn boot_info(&self) -> u64 {
        self.boot_info
    }
}

pub(crate) fn exit_success() -> ! {
    tairix_arch_x86_64::qemu_exit::exit_success()
}

pub(crate) fn park() -> ! {
    tairix_arch_x86_64::reset::park_cpu()
}

/// The `isa-debug-exit` device carries no code: [`crate::fail`] has already
/// said it.
pub(crate) fn exit_failure(_code: NonZeroU16) -> ! {
    tairix_arch_x86_64::qemu_exit::exit_failure()
}

/// Write `bytes` to the console as they are.
pub fn write_console(bytes: &[u8]) {
    let mut com1 = tairix_arch_x86_64::serial::Serial::at(tairix_arch_x86_64::serial::COM1_BASE);
    for &byte in bytes {
        com1.write_byte(byte);
    }
}

/// Whether the current CPU has interrupt taking masked: `RFLAGS.IF` clear.
#[must_use]
pub fn interrupts_masked() -> bool {
    let rflags: u64;
    // SAFETY: pushing and popping `RFLAGS` touches only the stack slot the
    // pair itself uses.
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) rflags, options(preserves_flags));
    }
    rflags & (1 << 9) == 0
}

/// The physical address of `virt`, an address in the kernel image window.
#[must_use]
pub fn frame_phys(virt: u64) -> u64 {
    virt - tairix_arch_x86_64::paging::KERNEL_VMA_BASE
}

#[doc(hidden)]
pub fn __serial_panic(info: &PanicInfo<'_>) -> ! {
    tairix_arch_x86_64::panic::handle_panic_via_serial(info)
}

#[doc(hidden)]
#[macro_export]
macro_rules! __port_entry {
    ($run:path) => {
        /// The boot trampoline's entry.
        ///
        /// # Safety
        ///
        /// Called once, by the trampoline on the boot CPU, with the address it
        /// received.
        #[no_mangle]
        pub unsafe extern "C" fn kernel_main(boot_info: u64) -> ! {
            // SAFETY: this entry's own contract makes `boot_info` the
            // trampoline's.
            $run(unsafe { $crate::Boot::from_trampoline(boot_info) })
        }
    };
}
