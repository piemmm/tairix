//! The graphical verticals (`plans/DISPLAY.md`), judged over the production
//! boot: the login screen reaches the display, its program read from the disk
//! once, ahead of its start.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_witness::{GreeterFrame, GreeterRecords};
use tairix_log::Event;

/// The records the greeter's arrival on the display is read from.
const RECORDS: GreeterRecords = GreeterRecords {
    app_loaded: tairix_appload::events::APP_LOADED,
    endpoint_created: tairix_kernel_ipc::AuditEvent::CallEndpointCreated.id(),
    first_present: tairix_display::events::FIRST_PRESENT,
};

tairix_itest_finisher::failure_table! {
    /// What kept the login screen from the display, or late.
    pub enum Step {
        /// What `login` had read ahead of the start was gone by then.
        LoadedAgain = 1 => "the greeter was read from the disk a second time",
    }
}

/// Passes once the greeter loads and the display's server presents its first
/// frame; fails if the greeter loads twice.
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
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        let presented = self.0.observe(event, stream, RECORDS);
        if self.0.loaded_again() {
            Verdict::Fail(Step::LoadedAgain)
        } else if presented {
            Verdict::Pass("the greeter's first frame reached the display")
        } else {
            Verdict::Pending
        }
    }
}
