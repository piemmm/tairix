//! What every port's boot path records under one id, whichever architecture
//! booted, so an audit consumer decodes one stable contract.
//!
//! The ids sit in the `kernel/core`-owned `4000..5000` range (`lib/log`'s
//! subsystem ranges), clear of `kernel/core`'s own phase events: these are
//! logged before the kernel core is entered, or by a CPU that has left it.
//! They are part of the audit contract and are never renumbered.

use tairix_log::EventId;

/// The boot reached its port's paged init point.
pub const BOOT_REACHED: EventId = EventId(4097);

/// The boot failed before the hand-off to the kernel core, and parks.
pub const BOOT_INIT_FAILED: EventId = EventId(4099);

/// A started secondary CPU stopped, failing closed: it could not take its
/// own interrupts, or it left the kernel's dispatch loop.
pub const SECONDARY_PARKED: EventId = EventId(4102);

/// A boot-record field's spelling of `value`. `&'static`, so the record takes
/// no allocation.
#[must_use]
pub const fn flag(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}
