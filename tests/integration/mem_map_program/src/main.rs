//! SPAWN stage `SP5b-2` fixture program: anonymous memory through `abi-v1`
//! `mem_map`/`mem_unmap`, for the memory vertical
//! (`tests/integration/mem_vertical`).
//!
//! It maps a region where the kernel places it, which must read as zeros,
//! verifies a pattern there and gives it back; then maps a region `FIXED` at the
//! address its argument vector names, which must read as zeros too though its
//! memory may be the first's, verifies it, unmaps it, and reads it, which must
//! kill it with a fault, since nothing holds the range any more. Each failure
//! before that read exits with a distinct status, which the vertical reports.
//! On the host it is an inert stub so the host tooling still covers the crate.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::{MapFlags, PAGE_SIZE};
    use tairix_digits::decimal::parse;
    use tairix_test_mem_wire::REGION_PAGES;

    const REGION_LEN: usize = REGION_PAGES * PAGE_SIZE;

    /// The placed map was refused.
    const FAIL_PLACE: i32 = 11;
    /// The placed region did not hold its pattern.
    const FAIL_PLACED_VERIFY: i32 = 12;
    /// The placed region could not be given back.
    const FAIL_PLACED_UNMAP: i32 = 13;
    /// No `FIXED` address in the argument vector.
    const FAIL_ARGS: i32 = 14;
    /// The `FIXED` map was refused, or placed elsewhere.
    const FAIL_FIXED: i32 = 15;
    /// The `FIXED` region did not hold its pattern.
    const FAIL_VERIFY: i32 = 16;
    /// The `FIXED` region could not be unmapped.
    const FAIL_UNMAP: i32 = 17;
    /// The released range still read.
    const FAIL_NO_FAULT: i32 = 18;
    /// The placed region held something as it was mapped.
    const FAIL_PLACED_STALE: i32 = 19;
    /// The `FIXED` region held something as it was mapped.
    const FAIL_FIXED_STALE: i32 = 20;

    const fn pattern_byte(i: usize) -> u8 {
        (i.to_le_bytes()[0] ^ 0xA5).wrapping_add(0x11)
    }

    /// The region at `base`, as a pointer the mapping's address carries.
    fn region(base: u64) -> Option<*mut u8> {
        usize::try_from(base)
            .ok()
            .map(core::ptr::with_exposed_provenance_mut::<u8>)
    }

    /// Whether the `REGION_LEN` bytes at `region`, just mapped, read as zeros.
    fn reads_zero(region: *mut u8) -> bool {
        // SAFETY: `region` names a `REGION_LEN`-byte mapping the caller just
        // made, which nothing else in this program refers to.
        (0..REGION_LEN).all(|i| unsafe { region.add(i).read_volatile() } == 0)
    }

    /// Whether the `REGION_LEN` bytes at `region` hold the pattern once it is
    /// written.
    fn holds_pattern(region: *mut u8) -> bool {
        for i in 0..REGION_LEN {
            // SAFETY: `region` names a `REGION_LEN`-byte mapping the caller
            // just made, which nothing else in this program refers to.
            unsafe { region.add(i).write_volatile(pattern_byte(i)) };
        }
        // SAFETY: as above.
        (0..REGION_LEN).all(|i| unsafe { region.add(i).read_volatile() } == pattern_byte(i))
    }

    fn main() -> i32 {
        let Ok(placed) = u64::try_from(tairix_rt::mem_map(REGION_LEN, MapFlags::empty(), 0)) else {
            return FAIL_PLACE;
        };
        let Some(first) = region(placed) else {
            return FAIL_PLACE;
        };
        if !reads_zero(first) {
            return FAIL_PLACED_STALE;
        }
        if !holds_pattern(first) {
            return FAIL_PLACED_VERIFY;
        }
        if tairix_rt::mem_unmap(placed, REGION_LEN) != 0 {
            return FAIL_PLACED_UNMAP;
        }

        let Some(fixed) = tairix_rt::arg(1).and_then(parse) else {
            return FAIL_ARGS;
        };
        if u64::try_from(tairix_rt::mem_map(REGION_LEN, MapFlags::FIXED, fixed)) != Ok(fixed) {
            return FAIL_FIXED;
        }
        let Some(region) = region(fixed) else {
            return FAIL_FIXED;
        };
        if !reads_zero(region) {
            return FAIL_FIXED_STALE;
        }
        if !holds_pattern(region) {
            return FAIL_VERIFY;
        }
        if tairix_rt::mem_unmap(fixed, REGION_LEN) != 0 {
            return FAIL_UNMAP;
        }
        // SAFETY: the range is mapped by nothing, so the read faults and the
        // kernel ends the task before it completes; no Rust reference names
        // the range.
        let _ = unsafe { region.read_volatile() };
        FAIL_NO_FAULT
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
