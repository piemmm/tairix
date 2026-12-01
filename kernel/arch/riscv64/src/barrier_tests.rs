//! Host pins that every block changing whether this hart takes interrupts, or
//! waiting for one, is a compiler barrier: a `nomem` block lets the compiler
//! move a memory access across it, out of the section its interrupt handlers
//! must not observe. The blocks cannot run on the host, so they are read from
//! the port's sources; the needles live here, where none can match itself.

use std::path::Path;
use std::string::String;
use std::vec::Vec;

use tairix_fuzzseed::asm::{crossable_blocks_running, mnemonic};

use crate::flags_tests::written_csr;

/// Whether `instruction` writes `sstatus` or `sie`, or waits for an interrupt.
fn moves_the_interrupt_mask(instruction: &str) -> bool {
    mnemonic(instruction) == Some("wfi")
        || written_csr(instruction).is_some_and(|csr| {
            matches!(
                csr.to_ascii_lowercase().as_str(),
                "sstatus" | "0x100" | "sie" | "0x104"
            )
        })
}

#[test]
fn the_mask_and_wait_instructions_are_recognised() {
    for moves in [
        "wfi",
        "csrs sstatus, {}",
        "csrci sstatus, 2",
        "csrrci {0}, sstatus, 2",
        "csrs sie, {}",
        "CSRW 0x100, t0",
    ] {
        assert!(moves_the_interrupt_mask(moves), "{moves}");
    }
    for leaves in ["csrr {}, sstatus", "csrw 0x150, {register}", "wfe", "fence"] {
        assert!(!moves_the_interrupt_mask(leaves), "{leaves}");
    }
}

#[test]
fn every_block_moving_the_interrupt_mask_is_a_compiler_barrier() {
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
    let (running, crossable) =
        crossable_blocks_running(root, moves_the_interrupt_mask).expect("the port's sources");
    assert!(running > 0, "the scan found no block to check");
    assert_eq!(crossable, Vec::<String>::new());
}

/// A parked hart enables no source and leaves no timer armed before it
/// waits: `wfi` heeds `sie`, so one left enabled would wake it for ever.
#[test]
fn a_parked_hart_disables_every_source_before_it_waits() {
    // Compiled in, so the isolated interpreter reads it too.
    let source = include_str!("kernel_arch.rs");
    let body = source
        .split_once("fn park() -> ! {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("park's body");
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("park: {needle}"))
    };
    let waits = at("loop {");
    assert!(
        at("disable_interrupt_sources()") < waits,
        "sie cleared first"
    );
    assert!(
        at("set_timer(u64::MAX)") < waits,
        "the timer disarmed first"
    );
}
