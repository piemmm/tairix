//! The fault vertical behind an `amd-iommu`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
extern crate alloc;

#[cfg(itest_x86_64)]
mod vertical;

/// QEMU's AMD-Vi model writes a refused access's direction into event-record
/// bits the specification gives other meanings, and, through 11.0, builds an
/// event field's mask from its start bit in the whole record rather than in
/// its word, so the address never lands: its records state neither.
#[cfg(itest_x86_64)]
const RECORDS: vertical::Records = vertical::Records {
    direction: false,
    address: false,
};

#[cfg(not(itest_x86_64))]
fn main() {}
