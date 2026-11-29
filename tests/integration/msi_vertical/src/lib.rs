//! The MSI-isolation vertical (`plans/IOMMU.md` IOM18.2), its port-neutral
//! half: the two `edu` functions the runner plants on the board's generic PCI
//! host, their resources and messages, and the interrupts the port's handler
//! takes. Each port's shell brings its interrupt translation up, maps the
//! functions' messages, and judges what arrived.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
mod arrivals;
#[cfg(freestanding)]
mod sources;

#[cfg(freestanding)]
pub use arrivals::{arrive, arrived, await_arrival, expect_arrivals, MAPPED};
#[cfg(freestanding)]
pub use sources::{host, sources, Source, Sources};

/// Why a run stopped: the step, and what it saw there where the site says.
#[cfg(freestanding)]
pub type Refusal = (Step, Option<&'static str>);

/// End the run as `outcome` says: `passed` on success, else the step it
/// stopped at, beside what it saw there.
#[cfg(freestanding)]
pub fn finish(passed: &'static str, outcome: Result<(), Refusal>) -> ! {
    match outcome {
        Ok(()) => tairix_itest_port_kernel::pass(passed),
        Err((step, None)) => tairix_itest_port_kernel::fail(step),
        Err((step, Some(what))) => tairix_itest_port_kernel::fail_with(
            step,
            tairix_log::Field {
                key: "detail",
                value: tairix_log::FieldValue::Str(what),
            },
        ),
    }
}

#[cfg(freestanding)]
tairix_itest_finisher::failure_table! {
    /// Why the MSI-isolation vertical failed.
    pub enum Step {
        /// The tree named no part the run needs; the `missing` field says
        /// which.
        Discovery = 1 => "the board's tree named no part the run needs",
        /// The interrupt translation would not come up.
        BringUp = 2 => "the interrupt translation would not come up",
        /// The functions' messages could not be mapped or confined.
        Map = 3 => "the functions' messages could not be mapped",
        /// A function's resources or message would not be set out.
        Source = 4 => "a function's resources or message would not be set out",
        /// An interrupt arrived that its message was not given, or one
        /// never mapped arrived at all.
        Forged = 5 => "an interrupt arrived that no message was given",
    }
}
