//! The `seatgrab` fixture's vocabulary (`plans/DISPLAY.md` D14), read by the
//! program, by the switch-user vertical's guest and by its host script.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_log::EventId;

/// The bundle's name, which the kernel attests its process by.
pub const COMMAND: &str = "seatgrab";

/// The program was refused the screen for the first time, and goes on asking.
pub const REFUSED_EVENT: EventId = EventId(4515);

/// The [`REFUSED_EVENT`] record's message, which the host script waits for before
/// it puts the claim to the test.
pub const REFUSED_MESSAGE: &str = "seatgrab was refused the screen and keeps asking";
