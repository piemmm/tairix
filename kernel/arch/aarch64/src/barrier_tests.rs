//! Host pins that every block changing whether this CPU takes interrupts, or
//! waiting for one, is a compiler barrier: a `nomem` block lets the compiler
//! move a memory access across it, out of the section its interrupt handlers
//! must not observe. The blocks cannot run on the host, so they are read from
//! the port's sources; the needles live here, where none can match itself.

use std::path::Path;
use std::string::String;
use std::vec::Vec;

use tairix_fuzzseed::asm::{crossable_blocks_running, mnemonic};

/// Whether `instruction` writes `DAIF` or waits for an interrupt.
fn moves_the_interrupt_mask(instruction: &str) -> bool {
    match mnemonic(instruction) {
        Some("wfi") => true,
        Some("msr") => instruction.split_once(' ').is_some_and(|(_, operands)| {
            operands
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("daif")
        }),
        _ => false,
    }
}

#[test]
fn the_mask_and_wait_instructions_are_recognised() {
    for moves in [
        "wfi",
        "msr daif, {0}",
        "msr DAIFSet, #2",
        "msr daifclr, #{f}",
    ] {
        assert!(moves_the_interrupt_mask(moves), "{moves}");
    }
    for leaves in ["mrs {0}, daif", "wfe", "msr ttbr0_el1, {0}", "isb"] {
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
