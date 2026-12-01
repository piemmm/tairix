//! `unsafe extern "C" fn tairix_arch_x86_64_main` — the Rust side of the boot
//! trampoline.
//!
//! The 32-bit assembly in `boot.s` finishes by `call`ing this symbol with
//! the boot magic in `%rdi` and the boot-info pointer in `%rsi`
//! (System V AMD64 ABI, see `boot.s` SAFETY-INVARIANT 7). The magic is
//! either the multiboot2 bootloader magic (a multiboot2 loader entered `_start`) or the
//! PVH start-info magic (QEMU's `-kernel` ELF loader entered
//! `pvh_start`).
//!
//! This function validates the magic, records which protocol delivered
//! the boot info (`crate::bootinfo`), and then transfers control to a
//! binary-supplied `unsafe extern "C" fn kernel_main(boot_info) -> !`. Every
//! test binary defines that symbol exactly once.

use crate::panic::refuse;
use crate::{bootinfo, pic, pio, pvh, MULTIBOOT2_BOOTLOADER_MAGIC};

extern "C" {
    /// Provided by the test binary. Must not return.
    ///
    /// The single `boot_info` parameter carries the verbatim physical
    /// address the loader passed in `%ebx`, which a binary that needs it
    /// parses through `crate::bootinfo::BootData::load`. The binary runs on
    /// the kernel root, so nothing physical is reachable as itself.
    fn kernel_main(boot_info: u64) -> !;
}

/// The trampoline jumps here. Called *exactly once* on the boot CPU.
///
/// # Behaviour
///
/// 1. Validates the boot magic against the two protocols the trampoline
///    accepts; anything else is a closed-fail (validate every input).
/// 2. Records the protocol in [`crate::bootinfo`] so
///    [`crate::bootinfo::BootData::load`] can dispatch without
///    re-guessing; a second record attempt is a boot-path defect and
///    also fails closed.
/// 3. Quiesces the legacy 8259 PICs ([`crate::pic`]): a BIOS-style
///    hand-off (`SeaBIOS` in front of PVH direct boot, or a real
///    legacy-boot machine) leaves them unmasked at vector base 8, where
///    the first PIT tick taken with `IF=1` would be decoded as `#DF`.
/// 4. Installs the boot descriptor tables
///    ([`crate::percpu::install_boot_tables`]), so every exception reaches
///    the fatal path — and a binary that installed no fault handler gets the
///    port's own report — instead of triple-faulting through the invalid
///    IDTR `boot.s` leaves. A binary observes its own faults through the
///    fault-handler slot, and the kernel replaces the tables with its
///    per-CPU ones.
/// 5. Lifts the limit firmware can put on the CPU's basic `CPUID` leaves
///    ([`crate::cpuid`]), which would hide what the CPU offers past them,
///    and records the outcome for the boot to report.
/// 6. Refuses a CPU that offers no execute-disable, which `boot.s` arms only
///    where offered: every root the kernel builds maps data and the direct
///    map non-executable.
/// 7. Moves onto the kernel root under the kernel's protections
///    ([`crate::paging::enter_kernel_root`], [`crate::protection`]), leaving
///    the trampoline's identity window behind, so no binary runs where a
///    stray kernel access to a low address or a user page lands in memory.
/// 8. Transfers to the binary-supplied `kernel_main`.
///
/// # Safety
///
/// Called once, by `boot.s` on the boot CPU with its invariants holding
/// (interrupts disabled, `AC` clear, on its identity window), with the
/// loader's magic and `boot_info` as it received them and `boot_tables` the
/// reservation `linker.ld` sizes for the boot descriptor tables.
#[no_mangle]
pub unsafe extern "C" fn tairix_arch_x86_64_main(
    magic: u64,
    boot_info: u64,
    boot_tables: *mut crate::percpu::BootTables,
) -> ! {
    // The magic arrives in `%rdi` zero-extended from the 32-bit value
    // the entry stub placed in `%edi`. Only the low 32 bits carry the
    // magic; the truncation is the documented 32-bit entry ABI of both
    // protocols.
    let magic32 = u32::try_from(magic & 0xFFFF_FFFF).unwrap_or(0);
    let protocol = match magic32 {
        MULTIBOOT2_BOOTLOADER_MAGIC => bootinfo::BootProtocol::Multiboot2,
        pvh::PVH_BOOT_MAGIC => bootinfo::BootProtocol::Pvh,
        _ => refuse("entered by neither of the two supported loaders"),
    };
    if bootinfo::record(protocol).is_err() {
        refuse("the boot protocol was recorded twice");
    }
    pic::remap_and_mask_all(&pio::x86_port_io8());
    if !boot_tables.is_aligned() {
        refuse("the boot descriptor tables' reservation is misaligned");
    }
    // SAFETY: the boot CPU, once, with interrupts disabled, and
    // `boot_tables` is the reservation `linker.ld` sizes for them, which
    // `boot.s` hands over and nothing else uses.
    if unsafe { crate::percpu::install_boot_tables(boot_tables) }.is_err() {
        refuse("the boot descriptor tables were refused");
    }
    // SAFETY: CPL 0, after the tables, so a fault is reported.
    let uncapped = unsafe { crate::cpuid::lift_limit() };
    if crate::cpuid::record_boot_cpu(uncapped.limit()).is_err() {
        refuse("the boot CPU's CPUID limit was recorded twice");
    }
    // SAFETY: CPL 0; `IA32_EFER` is architectural on every x86-64 CPU.
    let efer = unsafe { crate::msr::read(crate::syscall_entry::IA32_EFER) };
    if efer & crate::syscall_entry::EFER_NXE == 0 {
        refuse("the boot CPU offers no execute-disable");
    }
    // SAFETY: the boot CPU, once, with interrupts disabled and `AC` clear
    // (`boot.s` writes `RFLAGS` whole), on the trampoline's root, and with
    // the descriptor tables just installed in the image's boot data rather
    // than the identity window.
    if let Err(reason) = unsafe { crate::paging::enter_kernel_root(&uncapped) } {
        refuse(reason);
    }
    // SAFETY: the binary's `kernel_main` is called once, here, on the boot
    // CPU with interrupts still disabled, with the verbatim boot-info
    // address: the contract it states.
    unsafe { kernel_main(boot_info) }
}
