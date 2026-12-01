//! What the fatal-fault verticals fault on and the record each must end on
//! (`plans/OPEN-DEFECTS.md` D146): the kernels take their target from here and
//! the runner its expectation, so the two cannot drift.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_arch_api::fatal::KERNEL_FAULT;

/// Where the aarch64 vertical branches: outside both translation regimes,
/// the value D146's corrupted vtable slot held.
pub const AARCH64_WILD_TARGET: u64 = 0x3ff0_0000_0000_0000;

/// What the x86_64 verticals read: a user-half address the kernel root
/// leaves unmapped.
pub const X86_64_UNMAPPED: u64 = 0x1_0000_0000;

/// The record the aarch64 vertical must end on: a level-0 translation fault
/// on fetching [`AARCH64_WILD_TARGET`].
pub const AARCH64_RECORD: &[&str] = &[
    KERNEL_FAULT.message,
    "cpu=0",
    "syndrome=0x0000000086000004",
    "fault_addr=0x3ff0000000000000",
    "fault_pc=0x3ff0000000000000",
    "fault_sp=0x",
    "boot_stack_guard=intact",
];

/// The record the x86_64 verticals must end on: a `#PF` (vector 14, error
/// code 0) reading [`X86_64_UNMAPPED`], named by the CPU's APIC id.
pub const X86_64_RECORD: &[&str] = &[
    KERNEL_FAULT.message,
    "apic_id=0",
    "syndrome=0x0000000e00000000",
    "fault_addr=0x0000000100000000",
    "fault_sp=0x",
    "boot_stack_guard=intact",
];

/// The record the riscv64 vertical must end on: a breakpoint (`scause` 3),
/// named by the hart's dense CPU id.
pub const RISCV64_RECORD: &[&str] = &[
    KERNEL_FAULT.message,
    "cpu=0",
    "syndrome=0x0000000000000003",
    "fault_addr=0x",
    "fault_sp=0x",
    "boot_stack_guard=intact",
];

/// How far below the boot stack the aarch64 stack-overrun vertical's store
/// reaches: one pre-indexed pair.
pub const AARCH64_OVERRUN_BYTES: u64 = 16;

/// The record the aarch64 stack-overrun vertical must end on: the guard took
/// the store, which faulted again on the reserve stack.
pub const AARCH64_STACK_OVERRUN_RECORD: &[&str] = &[
    KERNEL_FAULT.message,
    "cpu=0",
    "syndrome=0x000000009600004f",
    "fault_addr=0xffffffffc0",
    "fault_sp=0xffffffffc0",
    "boot_stack_guard=faulted",
    "boot_stack_overrun_bytes=0x0000000000000010",
];

/// How far below the boot stack the x86_64 double-fault vertical's `push`
/// reaches: one word.
pub const X86_64_OVERRUN_BYTES: u64 = 8;

/// The record the x86_64 double-fault vertical must end on: `#DF`, with `CR2`
/// naming the push the guard stopped and no stack.
pub const X86_64_DOUBLE_FAULT_RECORD: &[&str] = &[
    KERNEL_FAULT.message,
    "apic_id=0",
    "syndrome=0x0000000800000000",
    "fault_addr=0xffffffff80",
    "fault_sp=null",
    "boot_stack_guard=faulted",
    "boot_stack_overrun_bytes=0x0000000000000008",
];

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;

    use super::*;

    #[test]
    fn each_record_names_the_address_its_vertical_faults_on() {
        let aarch64_addr = format!("fault_addr={AARCH64_WILD_TARGET:#018x}");
        let aarch64_pc = format!("fault_pc={AARCH64_WILD_TARGET:#018x}");
        let x86_64_addr = format!("fault_addr={X86_64_UNMAPPED:#018x}");
        assert!(AARCH64_RECORD.contains(&aarch64_addr.as_str()));
        assert!(AARCH64_RECORD.contains(&aarch64_pc.as_str()));
        assert!(X86_64_RECORD.contains(&x86_64_addr.as_str()));
    }

    #[test]
    fn each_overrun_record_names_the_bytes_its_store_reached() {
        for (record, bytes) in [
            (AARCH64_STACK_OVERRUN_RECORD, AARCH64_OVERRUN_BYTES),
            (X86_64_DOUBLE_FAULT_RECORD, X86_64_OVERRUN_BYTES),
        ] {
            let overrun = format!("boot_stack_overrun_bytes={bytes:#018x}");
            assert!(record.contains(&overrun.as_str()), "{overrun}");
        }
    }
}
