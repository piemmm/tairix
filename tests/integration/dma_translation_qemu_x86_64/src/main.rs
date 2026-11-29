//! The MI0 vertical behind an `intel-iommu`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod hardware;
#[cfg(itest_x86_64)]
mod kernel;

#[cfg(itest_x86_64)]
use hardware::RUN;

#[cfg(not(itest_x86_64))]
fn main() {}
