//! `unsafe extern "C" fn tairix_arch_riscv64_main` — the Rust side of the boot
//! trampoline.
//!
//! The assembly in `boot.s` finishes by `call`ing this symbol with the
//! SBI hand-off registers preserved (`a0 = hartid`, `a1 = DTB pointer`;
//! System V riscv64 calling convention). This function transfers
//! control to the binary-supplied `unsafe extern "C" fn kernel_main(hartid,
//! dtb) -> !`, mirroring the x86_64 port's `tairix_arch_x86_64_main`
//! seam: each test binary (and the production kernel binary) defines
//! `kernel_main` exactly once.

extern "C" {
    /// Provided by the linked binary. Must not return.
    ///
    /// `hartid` is the boot hart id and `dtb` is the physical address
    /// of the flattened device tree, both as handed over by OpenSBI and
    /// forwarded verbatim by `boot.s`.
    fn kernel_main(hartid: u64, dtb: u64) -> !;
}

/// The trampoline jumps here, exactly once, on the boot hart.
///
/// The trap vector is armed before `kernel_main` runs, so no binary can
/// take a trap with `stvec` still holding whatever the firmware left there:
/// every fault reaches the fatal path, and with no fault handler installed
/// that path reports the cause rather than trapping silently. No interrupt
/// source is enabled. There is no equivalent of x86_64's multiboot-magic
/// validation: the SBI boot protocol carries no magic, and the DTB is
/// validated by [`crate::fdt::Fdt`] when the boot pipeline parses it.
///
/// # Safety
///
/// Called once, by `boot.s` on the boot hart with its invariants holding
/// (S-mode, paging off, stack established), with `hartid` and `dtb` as
/// OpenSBI handed them.
#[no_mangle]
pub unsafe extern "C" fn tairix_arch_riscv64_main(hartid: u64, dtb: u64) -> ! {
    // SAFETY: the boot hart with a stack established, before any interrupt
    // source is armed — the contract `install_trap_vector` states, which
    // `boot.s` guarantees here.
    unsafe { crate::trap::install_trap_vector() };
    // SAFETY: the binary's `kernel_main` is called once, here, on the boot
    // hart with OpenSBI's `a0` and `a1`: the contract it states.
    unsafe { kernel_main(hartid, dtb) }
}
