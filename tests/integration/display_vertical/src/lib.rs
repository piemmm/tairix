//! The graphical verticals (`plans/DISPLAY.md`), judged over the production
//! boot: the login screen reaches the display.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use tairix_itest_boot_chassis::{NoFailure, Stream, Verdict, Witness};
use tairix_itest_witness::{GreeterFrame, GreeterRecords};
use tairix_log::Event;

/// The records the greeter's arrival on the display is read from.
const RECORDS: GreeterRecords = GreeterRecords {
    app_loaded: tairix_appload::events::APP_LOADED,
    endpoint_created: tairix_kernel_ipc::AuditEvent::CallEndpointCreated.id(),
    first_present: tairix_display::events::FIRST_PRESENT,
};

/// Passes once the greeter loads and the display's server presents its first
/// frame.
pub struct GreeterPresented(GreeterFrame);

impl GreeterPresented {
    /// Nothing seen yet.
    #[must_use]
    pub const fn new() -> Self {
        Self(GreeterFrame::new())
    }
}

impl Default for GreeterPresented {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for GreeterPresented {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if self.0.observe(event, stream, RECORDS) {
            Verdict::Pass("the greeter's first frame reached the display")
        } else {
            Verdict::Pending
        }
    }
}
