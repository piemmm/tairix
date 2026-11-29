//! The input-autoload verticals (`plans/DEVICES.md`), judged over the
//! production boot: a key the runner injects travels from the device, through
//! the driver the boot autoloaded into its own process, to the kernel's input
//! delivery.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use tairix_itest_boot_chassis::{NoFailure, Stream, Verdict, Witness};
use tairix_itest_witness::field_str;
use tairix_kernel_core::AuditEvent;
use tairix_log::Event;

/// Passes once the kernel delivers a key event.
pub struct KeyDelivered;

impl KeyDelivered {
    /// The one witness of its kind.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for KeyDelivered {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for KeyDelivered {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Audit {
            return Verdict::Pending;
        }
        if event.id == AuditEvent::InputDelivered.id() && field_str(event, "kind") == Some("key") {
            Verdict::Pass("the kernel delivered the injected key")
        } else {
            Verdict::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_log::{EventId, Field, FieldValue, Level};

    fn delivered(id: EventId, kind: &'static str, stream: Stream) -> Verdict<NoFailure> {
        let fields = [Field {
            key: "kind",
            value: FieldValue::Str(kind),
        }];
        KeyDelivered::new().observe(
            &Event {
                level: Level::Info,
                id,
                message: "",
                fields: &fields,
            },
            stream,
        )
    }

    #[test]
    fn only_a_delivered_key_passes() {
        assert!(matches!(
            delivered(AuditEvent::InputDelivered.id(), "key", Stream::Audit),
            Verdict::Pass(_)
        ));
        let pointer = delivered(AuditEvent::InputDelivered.id(), "pointer", Stream::Audit);
        assert_eq!(pointer, Verdict::Pending);
        assert_eq!(
            delivered(EventId(1), "key", Stream::Audit),
            Verdict::Pending
        );
        let forged = delivered(AuditEvent::InputDelivered.id(), "key", Stream::Log);
        assert_eq!(
            forged,
            Verdict::Pending,
            "a process cannot forge the kernel's record"
        );
    }
}
