//! The guarded user-copy verticals, over the production boot: once the boot
//! completes, a kernel fault inside the guarded copy window surfaces as the
//! copy's error with the CPU running on, and the supervisor protection the
//! port holds every CPU to (SMAP, PAN, a clear `SUM`) stops a guarded copy
//! reading a user page by its user address while the kernel's own mapping of
//! the page reads it (`tests/SECURITY.md`).
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

mod boot;
pub use boot::{BootRecords, Cue};

#[cfg(freestanding)]
mod vertical;
#[cfg(freestanding)]
pub use vertical::{claim_fault_slot, GuardedCopy, Port};

/// Where the probe page is mapped for user code: a user address on every
/// port, above the window a port's roots identity-map low memory through.
pub const PROBE_VA: u64 = 16 << 30;

/// A user address the probe page's root leaves unmapped.
pub const UNMAPPED_VA: u64 = 32 << 30;

tairix_itest_finisher::failure_table! {
    /// Where a guarded user-copy vertical failed.
    pub enum Step {
        /// The fault handler slot was already claimed.
        FaultSlot = 1 => "the fault handler slot was already claimed",
        /// A fault escaped the copy window; the transcript names it.
        Escaped = 2 => "a kernel fault escaped the guarded copy window",
        /// The boot left the guarded copy unarmed.
        NotInstalled = 3 => "the boot installed no guarded copy",
        /// An intact copy did not move its bytes.
        IntactCopy = 4 => "an intact guarded copy did not move its bytes exactly",
        /// A copy over an unmapped page did not report the fault.
        FaultNotReported = 5 => "a guarded copy over an unmapped page reported no fault",
        /// The CPU is not held to the port's protection.
        NotHeld = 6 => "the CPU is not held to the port's supervisor protection",
        /// A guarded copy read a user page by its user address.
        UserPageRead = 7 => "a kernel read of a user page by its user address did not fault",
        /// The kernel's own mapping did not read the page.
        OwnMappingUnread = 8 => "the kernel's own mapping of the probe page did not read it",
        /// The port's stack-link probe misjudged a page.
        StackProbe = 9 => "the stack-link probe misjudged a page",
        /// The probe page's root could not be built.
        Space = 10 => "the probe page's root could not be built",
        /// The probe page is not mapped as asked.
        Map = 11 => "the probe page could not be mapped as a user page",
        /// The boot did not record the protections in force.
        Unrecorded = 12 => "the boot did not record every supervisor protection in force",
    }
}
