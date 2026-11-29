//! What the boot records before the run starts.

use core::sync::atomic::{AtomicBool, Ordering};

use tairix_itest_boot_chassis::Stream;
use tairix_itest_witness::field;
use tairix_kernel::KERNEL_BOOT_PROTECTIONS;
use tairix_kernel_core::AuditEvent;
use tairix_log::{Event, FieldValue, Level};

/// What a record cues the run to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// Nothing yet.
    Wait,
    /// The boot completed, having recorded every protection the port names
    /// in force.
    Run,
    /// The boot completed without recording them.
    Unrecorded,
}

/// The boot's records the run waits on: the protections it holds every CPU
/// to, which the kernel writes to its log, and its audited completion.
#[derive(Debug, Default)]
pub struct BootRecords {
    /// The boot recorded every protection the port names in force.
    in_force: AtomicBool,
}

impl BootRecords {
    /// Nothing recorded yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            in_force: AtomicBool::new(false),
        }
    }

    /// What `event`, written to `stream`, cues, for a port whose boot records
    /// each of `held` in force.
    #[must_use]
    pub fn read(&self, event: &Event<'_>, stream: Stream, held: &[&str]) -> Cue {
        match stream {
            Stream::Log => {
                if records_in_force(event, held) {
                    self.in_force.store(true, Ordering::Release);
                }
                Cue::Wait
            }
            Stream::Audit if event.id == AuditEvent::BootCompleted.id() => {
                if held.is_empty() || self.in_force.load(Ordering::Acquire) {
                    Cue::Run
                } else {
                    Cue::Unrecorded
                }
            }
            Stream::Audit => Cue::Wait,
        }
    }
}

/// Whether `event` is the boot's record of each of `held` in force.
fn records_in_force(event: &Event<'_>, held: &[&str]) -> bool {
    event.id == KERNEL_BOOT_PROTECTIONS
        && event.level == Level::Info
        && held
            .iter()
            .all(|key| matches!(field(event, key), Some(FieldValue::Bool(true))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_log::{EventId, Field};

    const HELD: &[&str] = &["smep", "smap"];

    fn read(
        boot: &BootRecords,
        id: EventId,
        level: Level,
        fields: &[Field<'_>],
        stream: Stream,
        held: &[&str],
    ) -> Cue {
        boot.read(
            &Event {
                level,
                id,
                message: "",
                fields,
            },
            stream,
            held,
        )
    }

    fn in_force(key: &'static str, held: bool) -> Field<'static> {
        Field {
            key,
            value: FieldValue::Bool(held),
        }
    }

    fn completed(boot: &BootRecords, held: &[&str]) -> Cue {
        read(
            boot,
            AuditEvent::BootCompleted.id(),
            Level::Info,
            &[],
            Stream::Audit,
            held,
        )
    }

    #[test]
    fn the_run_starts_once_the_boot_completes_with_every_protection_recorded() {
        let boot = BootRecords::new();
        let record = [in_force("smep", true), in_force("smap", true)];
        assert_eq!(
            read(
                &boot,
                KERNEL_BOOT_PROTECTIONS,
                Level::Info,
                &record,
                Stream::Log,
                HELD
            ),
            Cue::Wait
        );
        assert_eq!(completed(&boot, HELD), Cue::Run);
    }

    #[test]
    fn a_partial_warned_or_audited_record_leaves_the_protections_unrecorded() {
        let whole = [in_force("smep", true), in_force("smap", true)];
        let partial = [in_force("smep", true), in_force("smap", false)];
        let cases: [(Level, &[Field<'_>], Stream); 4] = [
            (Level::Info, &partial, Stream::Log),
            (Level::Info, &whole[..1], Stream::Log),
            (Level::Warn, &whole, Stream::Log),
            (Level::Info, &whole, Stream::Audit),
        ];
        for (level, fields, stream) in cases {
            let boot = BootRecords::new();
            assert_eq!(
                read(&boot, KERNEL_BOOT_PROTECTIONS, level, fields, stream, HELD),
                Cue::Wait
            );
            assert_eq!(completed(&boot, HELD), Cue::Unrecorded);
        }
    }

    #[test]
    fn only_the_audited_completion_starts_the_run() {
        let boot = BootRecords::new();
        let completion = AuditEvent::BootCompleted.id();
        assert_eq!(
            read(&boot, completion, Level::Info, &[], Stream::Log, &[]),
            Cue::Wait
        );
        assert_eq!(
            read(&boot, EventId(1), Level::Info, &[], Stream::Audit, &[]),
            Cue::Wait
        );
        assert_eq!(completed(&boot, &[]), Cue::Run);
    }
}
