//! `tairix-kernel` — the production freestanding x86_64 kernel binary.
//!
//! See `kernel/tairix-kernel/README.md` for the full design rationale.
//!
//! The binary is a thin wrapper around [`tairix_kernel::boot`]: it
//! supplies the `#[global_allocator]`, the `#[panic_handler]`, the
//! `unsafe extern "C" fn kernel_main` symbol the arch trampoline calls, and
//! the production COM1-backed log/audit sinks. Everything else — the
//! Multiboot2/ACPI parse, the `X86_64Arch` construction, per-CPU
//! init, the fail-closed syscall dispatch callback — lives in the
//! `tairix_kernel` library half so the QEMU integration test bin
//! (`tests/integration/kernel_arch_boot`) can re-use the same boot
//! pipeline with a different audit sink.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

// --- Freestanding production bin (`x86_64-tairix-none`) -----------

#[cfg(all(freestanding, kernel_isa = "x86_64"))]
mod kernel {
    use core::panic::PanicInfo;

    use tairix_kernel::kalloc::{Arena, BOOT_HEAP_BYTES};
    use tairix_kernel::{boot, handle_panic_via_kernel_core, FreeListAllocator};

    /// What boot allocates before the heap can grow from the frame allocator.
    static HEAP: Arena<BOOT_HEAP_BYTES> = Arena::ZERO;

    /// The global allocator, over [`HEAP`].
    ///
    /// SAFETY: the page-aligned `HEAP` static outlives the binary and the
    /// allocator is its only consumer.
    #[global_allocator]
    static ALLOCATOR: FreeListAllocator =
        unsafe { FreeListAllocator::new(HEAP.as_mut_ptr(), BOOT_HEAP_BYTES) };

    // --- Panic handler --------------------------------------------

    /// Forward to the shared bridge in `tairix_kernel::x86_64::panic_ctx`.
    /// See `panic_ctx.rs` for the full handler contract.
    #[panic_handler]
    fn tairix_kernel_panic(info: &PanicInfo<'_>) -> ! {
        handle_panic_via_kernel_core(info)
    }

    // --- Entry point ---------------------------------------------

    /// The symbol the arch crate's boot trampoline calls.
    ///
    /// The arch crate's `entry::tairix_arch_x86_64_main` validates the
    /// boot magic (multiboot2 or PVH), records the protocol, and
    /// forwards the unmodified `boot_info`
    /// pointer here. We hand the rest of the pipeline to
    /// [`tairix_kernel::boot`] with the production COM1-backed log
    /// and audit sinks: in production both go to the same serial
    /// console (the audit sink is intercepted by the QEMU
    /// integration test's bin only — see
    /// `tests/integration/kernel_arch_boot`).
    ///
    /// # Safety
    ///
    /// Called once, by the trampoline on the BSP with interrupts disabled,
    /// with the address it received: the state and record `boot` requires.
    #[no_mangle]
    pub unsafe extern "C" fn kernel_main(boot_info: u64) -> ! {
        // Log stream: the raw COM1 sink. Audit stream: the fan-out that both
        // renders to COM1 and retains the trail in the tail-able boot audit
        // ring the pre-boot Supervisor reads (`plans/NEW-SUPERVISOR.md`).
        let _ = tairix_kernel_core::install_boot_log_tail(
            &tairix_kernel::x86_64::boot::BOOT_AUDIT_RING,
        );
        // SAFETY: this entry's own contract is `boot`'s.
        unsafe {
            boot(
                boot_info,
                &ALLOCATOR,
                &tairix_kernel::console_layout::LOG_SINK,
                &tairix_kernel::x86_64::boot::AUDIT_SINK,
                tairix_log::Level::Info,
            )
        }
    }
}

// --- Freestanding production bin (`aarch64-unknown-none`) -------------
//
// `plans/PI.md` Stage P1. A thin wrapper around
// [`tairix_kernel::aarch64::boot::boot`]: it supplies the
// `#[global_allocator]`, the `#[panic_handler]`, and the
// `unsafe extern "C" fn kernel_main(dtb)` symbol the aarch64 boot trampoline
// (`tairix_arch_aarch64`'s `boot.s` → `entry.rs`) calls, then hands off
// to the boot pipeline with the port's PL011-backed console sink.
#[cfg(all(freestanding, kernel_isa = "aarch64"))]
mod kernel {
    use core::panic::PanicInfo;

    use tairix_kernel::aarch64::boot;
    use tairix_kernel::aarch64::panic_ctx::handle_panic_via_kernel_core;
    use tairix_kernel::kalloc::{Arena, BOOT_HEAP_BYTES};
    use tairix_kernel::FreeListAllocator;

    /// What boot allocates before the heap can grow from the frame
    /// allocator — the secondary-CPU stacks among them, which the MMU-off
    /// secondary entry reaches at their physical address.
    static HEAP: Arena<BOOT_HEAP_BYTES> = Arena::ZERO;

    /// The global allocator, over [`HEAP`].
    ///
    /// SAFETY: the page-aligned `HEAP` static outlives the binary and the
    /// allocator is its only consumer.
    #[global_allocator]
    static ALLOCATOR: FreeListAllocator =
        unsafe { FreeListAllocator::new(HEAP.as_mut_ptr(), BOOT_HEAP_BYTES) };

    /// Forward to the shared aarch64 panic bridge, which routes through
    /// `kernel_core::handle_panic` (registers + backtrace) once the arch
    /// handle is published, or parks the CPU with a pre-init serial record.
    #[panic_handler]
    fn tairix_kernel_panic_aarch64(info: &PanicInfo<'_>) -> ! {
        handle_panic_via_kernel_core(info)
    }

    /// The symbol the aarch64 boot trampoline calls (via
    /// `tairix_arch_aarch64_main`). Hands the verbatim DTB pointer, the
    /// production PL011-backed log/audit sinks, and the authoritative
    /// hardware-tree source to the boot pipeline. In production both the
    /// log and audit streams go to the same serial console; the
    /// boot-completed QEMU vertical replaces the audit sink (see
    /// `tests/integration/kernel_arch_boot_aarch64`) and the device-manager
    /// vertical replaces the hardware-tree source (see
    /// `tests/integration/devmgr_hwtree_qemu_aarch64`).
    ///
    /// # Safety
    ///
    /// Called once, on the boot CPU, by the arch entry once it has the CPU on
    /// the kernel root, with the tree it mapped read only for the kernel's
    /// life, or `0`: the state and tree `boot::boot` requires.
    #[no_mangle]
    pub unsafe extern "C" fn kernel_main(dtb: u64) -> ! {
        // Log stream: the raw PL011 sink. Audit stream: the fan-out that both
        // renders to the PL011 and retains the trail in the tail-able boot
        // audit ring the pre-boot Supervisor reads (`plans/NEW-SUPERVISOR.md`).
        let _ = tairix_kernel_core::install_boot_log_tail(&boot::BOOT_AUDIT_RING);
        // SAFETY: this entry's own contract is `boot`'s.
        unsafe {
            boot::boot(
                dtb,
                &ALLOCATOR,
                &tairix_kernel::console_layout::LOG_SINK,
                &boot::AUDIT_SINK,
                tairix_log::Level::Info,
                &tairix_kernel::hwtree_store::HW_TREE_SOURCE,
            )
        }
    }
}

// --- Freestanding production bin (`riscv64gc-unknown-none-elf`) -------
//
// `plans/PI.md` RV-P1. A thin wrapper around
// [`tairix_kernel::riscv64::boot::boot`]: it supplies the
// `#[global_allocator]`, the `#[panic_handler]`, and the
// `unsafe extern "C" fn kernel_main(hartid, dtb)` symbol the riscv64 boot
// trampoline (`tairix_arch_riscv64`'s `boot.s` → `entry.rs`) calls, then
// hands off to the boot pipeline with the port's SBI-backed console sink.
#[cfg(all(freestanding, kernel_isa = "riscv64"))]
mod kernel {
    use core::panic::PanicInfo;

    use tairix_kernel::kalloc::{Arena, BOOT_HEAP_BYTES};
    use tairix_kernel::riscv64::boot;
    use tairix_kernel::riscv64::panic_ctx::handle_panic_via_kernel_core;
    use tairix_kernel::FreeListAllocator;

    /// What boot allocates before the heap can grow from the frame
    /// allocator. In the NOLOAD `.heap` section (`riscv64-virt.ld`), after
    /// `__bss_end`, so the boot trampoline does not spend time zeroing it.
    #[link_section = ".heap"]
    static HEAP: Arena<BOOT_HEAP_BYTES> = Arena::ZERO;

    /// The global allocator, over [`HEAP`].
    ///
    /// SAFETY: the page-aligned `HEAP` static outlives the binary and the
    /// allocator is its only consumer.
    #[global_allocator]
    static ALLOCATOR: FreeListAllocator =
        unsafe { FreeListAllocator::new(HEAP.as_mut_ptr(), BOOT_HEAP_BYTES) };

    /// Forward to the shared riscv64 panic bridge, which routes through
    /// `kernel_core::handle_panic` (registers + backtrace) once the arch
    /// handle is published, or parks the hart with a pre-init SBI record.
    #[panic_handler]
    fn tairix_kernel_panic_riscv64(info: &PanicInfo<'_>) -> ! {
        handle_panic_via_kernel_core(info)
    }

    /// The symbol the riscv64 boot trampoline calls (via
    /// `tairix_arch_riscv64_main`). Hands the verbatim `a0`=hartid /
    /// `a1`=DTB hand-off values and the production SBI-backed log/audit
    /// sinks to the boot pipeline. In production both the log and audit
    /// streams go to the same serial console; the boot-completed QEMU
    /// vertical replaces the audit sink (see
    /// `tests/integration/kernel_arch_boot_riscv64`).
    ///
    /// # Safety
    ///
    /// Called once, by the trampoline on the boot hart, with `a0` and `a1` as
    /// OpenSBI handed them: the state and tree `boot::boot` requires.
    #[no_mangle]
    pub unsafe extern "C" fn kernel_main(hartid: u64, dtb: u64) -> ! {
        // Log stream: the raw SBI sink. Audit stream: the fan-out that both
        // renders to the SBI console and retains the trail in the tail-able
        // boot audit ring the pre-boot Supervisor reads
        // (`plans/NEW-SUPERVISOR.md`).
        let _ = tairix_kernel_core::install_boot_log_tail(&boot::BOOT_AUDIT_RING);
        // SAFETY: this entry's own contract is `boot`'s.
        unsafe {
            boot::boot(
                hartid,
                dtb,
                &ALLOCATOR,
                &tairix_kernel::console_layout::LOG_SINK,
                &boot::AUDIT_SINK,
                tairix_log::Level::Info,
            )
        }
    }
}

// --- Host stub -----------------------------------------------------
//
// On host triples (`cargo build --workspace` / `cargo test`) the
// crate's binary half has nothing to run: the freestanding kernel
// builds only for the bare-metal targets. The host stub keeps the
// crate compilable on the host so the workspace `cargo build` /
// `cargo test` invocations the rest of the project does succeed.
#[cfg(not(freestanding))]
fn main() {}
