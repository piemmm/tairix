//! ARM semihosting (`SYS_EXIT`) test-finisher helper.
//!
//! The QEMU `virt` board has no `SiFive` Test device; instead TAIRiX'
//! aarch64 QEMU verticals report their result through **ARM
//! semihosting** (Semihosting for AArch64, ARM DUI 0203). With QEMU run
//! under `-semihosting-config enable=on,target=native`, the guest
//! triggers a semihosting operation with the `HLT #0xF000` instruction,
//! the operation number in `x0`, and a parameter block pointer in `x1`.
//!
//! The [`SYS_EXIT`] (`0x18`) operation takes a two-word block
//! `{ reason, subcode }`. When `reason ==`
//! [`ADP_STOPPED_APPLICATION_EXIT`] QEMU exits the host process with
//! `subcode` as its status: `PASS_STATUS` from `exit_success`, and
//! `fail_status` of the code from `exit_failure`, both of
//! [`tairix_arch_api::qemu_exit`].

/// Semihosting operation number for `SYS_EXIT` (ARM DUI 0203).
pub const SYS_EXIT: u64 = 0x18;

/// `ADP_Stopped_ApplicationExit` reason code: paired with [`SYS_EXIT`],
/// it tells QEMU the second block word is the desired host-process exit
/// status (ARM DUI 0203 §5.5.2).
pub const ADP_STOPPED_APPLICATION_EXIT: u64 = 0x2_0026;

/// Tell QEMU the test passed and **never return**.
///
/// The park after the call is unreachable under QEMU (the call terminates the
/// process) but is the correct conservative behaviour on hardware without a
/// semihosting host.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn exit_success() -> ! {
    // SAFETY: the documented QEMU semihosting contract; the park
    // afterwards is unreachable on QEMU but a defence-in-depth
    // termination path on bare metal.
    unsafe { semihosting_exit(tairix_arch_api::qemu_exit::PASS_STATUS) }
}

/// Tell QEMU the test failed with `code` and **never return**.
///
/// See [`exit_success`]; this differs only in the status.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn exit_failure(code: core::num::NonZeroU16) -> ! {
    // SAFETY: identical to `exit_success`; see that function.
    unsafe { semihosting_exit(tairix_arch_api::qemu_exit::fail_status(code)) }
}

/// Issue the `SYS_EXIT` semihosting call with `status`, then park.
///
/// # Safety
///
/// The caller must guarantee a QEMU `virt`-board environment running
/// with semihosting enabled; the `HLT #0xF000` instruction is otherwise
/// an undefined-instruction trap.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
unsafe fn semihosting_exit(status: u8) -> ! {
    let block: [u64; 2] = [ADP_STOPPED_APPLICATION_EXIT, u64::from(status)];
    // SAFETY: `block` is a live two-word parameter block; its pointer is
    // passed in `x1` and the operation number in `x0`, per the AArch64
    // semihosting calling convention. QEMU reads the block and exits, so
    // the instruction does not return; the loop is a defensive park.
    unsafe {
        core::arch::asm!(
            "hlt #0xF000",
            in("x0") SYS_EXIT,
            in("x1") block.as_ptr(),
            options(nostack),
        );
    }
    loop {
        // SAFETY: `wfi` is a well-defined wait-for-interrupt hint with no
        // architectural side effects; looping defends against a wake-up.
        unsafe {
            core::arch::asm!("wfi", options(nostack, preserves_flags));
        }
    }
}
