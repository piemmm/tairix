//! Host pins that every block changing whether this CPU takes interrupts, or
//! halting until one comes, is a compiler barrier: a `nomem` block lets the
//! compiler move a memory access across it, out of the section its interrupt
//! handlers must not observe. The blocks cannot run on the host, so they are
//! read from the port's sources; the needles live here, where none can match
//! itself.

extern crate std;

use std::path::Path;
use std::string::String;
use std::vec::Vec;

use tairix_fuzzseed::asm::{crossable_blocks_running, mnemonic};

/// Whether `instruction` changes interrupt taking or waits for an interrupt.
fn moves_the_interrupt_mask(instruction: &str) -> bool {
    matches!(
        mnemonic(instruction),
        Some("cli" | "sti" | "hlt" | "popf" | "popfq")
    )
}

#[test]
fn the_mask_and_halt_instructions_are_recognised() {
    for moves in ["cli", "sti", "hlt", "popfq", "2: sti"] {
        assert!(moves_the_interrupt_mask(moves), "{moves}");
    }
    for leaves in ["pushfq", "pop {0}", "mov cr3, {r}", "pause", "stac"] {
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
