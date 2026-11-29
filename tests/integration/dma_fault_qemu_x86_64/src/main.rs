//! The fault vertical behind an `intel-iommu`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
extern crate alloc;

#[cfg(itest_x86_64)]
mod vertical;

/// The unit records which way a refused access went and the address it named.
#[cfg(itest_x86_64)]
const RECORDS: vertical::Records = vertical::Records {
    direction: true,
    address: true,
};

#[cfg(not(itest_x86_64))]
fn main() {}
