//! The direct-map verticals (`plans/OPEN-DEFECTS.md` D55), judged over the
//! production boot: a guest whose RAM tops what the boot trampoline maps must
//! still have every usable byte reachable through the direct map the boot
//! sizes from the discovered memory.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, Ordering};

use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_witness::field_u64;
use tairix_kernel::KERNEL_BOOT_DIRECT_MAP;
use tairix_kernel_core::AuditEvent;
use tairix_log::Event;

tairix_itest_finisher::failure_table! {
    /// Why a direct-map vertical failed.
    pub enum Step {
        /// The map covers no more than a boot that never read the memory.
        Floor = 1 => "the direct map was not sized past the trampoline's floor",
        /// A structural check of the live map did not hold.
        Structure = 2 => "a structural check of the direct map did not hold",
        /// The self-test left usable RAM the map cannot reach.
        Unreached = 3 => "the self-test left usable RAM outside the direct map",
        /// The boot completed before its map was graded.
        Ungraded = 4 => "boot completed without the direct-map record",
    }
}

/// A port's view of its live direct map.
pub trait Probe {
    /// The widest map, in gigabytes, a boot that never read the discovered
    /// memory builds.
    const FLOOR_GIB: u64;

    /// The port's structural checks of the live map, run once the boot has
    /// sized it: the first that fails, or `Ok`.
    ///
    /// # Errors
    ///
    /// Why the map is not what the port requires.
    fn structure() -> Result<(), &'static str>;
}

/// Grades the boot's direct-map record and that of its RAM self-test, which ends once
/// CPUs with nothing to run have been over all of it: passing when both are good and
/// the boot has completed.
pub struct DirectMap<P> {
    sized: AtomicBool,
    reached: AtomicBool,
    completed: AtomicBool,
    port: PhantomData<fn() -> P>,
}

impl<P> DirectMap<P> {
    /// Nothing graded yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            sized: AtomicBool::new(false),
            reached: AtomicBool::new(false),
            completed: AtomicBool::new(false),
            port: PhantomData,
        }
    }
}

impl<P> Default for DirectMap<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Probe> Witness for DirectMap<P> {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        let audited = stream == Stream::Audit;
        if !audited && event.id == KERNEL_BOOT_DIRECT_MAP {
            if field_u64(event, "gigabytes").is_none_or(|gib| gib <= P::FLOOR_GIB) {
                return Verdict::Fail(Step::Floor);
            }
            if let Err(why) = P::structure() {
                return Verdict::FailWith(Step::Structure, why);
            }
            self.sized.store(true, Ordering::Release);
        } else if !audited && event.id == AuditEvent::RamSelfTest.id() {
            let verified = field_u64(event, "verified_bytes");
            if verified.is_none_or(|bytes| bytes == 0)
                || field_u64(event, "unreachable_bytes") != Some(0)
            {
                return Verdict::Fail(Step::Unreached);
            }
            self.reached.store(true, Ordering::SeqCst);
        } else if audited && event.id == AuditEvent::BootCompleted.id() {
            if !self.sized.load(Ordering::Acquire) {
                return Verdict::Fail(Step::Ungraded);
            }
            self.completed.store(true, Ordering::SeqCst);
        } else {
            return Verdict::Pending;
        }
        // Two CPUs may each record one of the last two, so whichever is later sees both.
        if self.reached.load(Ordering::SeqCst) && self.completed.load(Ordering::SeqCst) {
            Verdict::Pass("the direct map reaches every usable byte")
        } else {
            Verdict::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_log::{EventId, Field, FieldValue, Level};

    struct Sound;

    impl Probe for Sound {
        const FLOOR_GIB: u64 = 4;

        fn structure() -> Result<(), &'static str> {
            Ok(())
        }
    }

    struct Broken;

    impl Probe for Broken {
        const FLOOR_GIB: u64 = 4;

        fn structure() -> Result<(), &'static str> {
            Err("broken")
        }
    }

    /// The stream the kernel writes `id` to: the boot's direct map and
    /// self-test go to its log sink.
    fn stream_of(id: EventId) -> Stream {
        if id == KERNEL_BOOT_DIRECT_MAP || id == AuditEvent::RamSelfTest.id() {
            Stream::Log
        } else {
            Stream::Audit
        }
    }

    fn record<W: Witness>(witness: &W, id: EventId, fields: &[Field<'_>]) -> Verdict<W::Step> {
        record_off(witness, id, fields, stream_of(id))
    }

    fn record_off<W: Witness>(
        witness: &W,
        id: EventId,
        fields: &[Field<'_>],
        stream: Stream,
    ) -> Verdict<W::Step> {
        witness.observe(
            &Event {
                level: Level::Info,
                id,
                message: "",
                fields,
            },
            stream,
        )
    }

    #[test]
    fn a_record_off_the_other_stream_proves_nothing() {
        let witness = DirectMap::<Sound>::new();
        let map = [unsigned("gigabytes", 8)];
        let test = self_test(1 << 30, 0);
        for (id, fields) in [
            (KERNEL_BOOT_DIRECT_MAP, &map[..]),
            (AuditEvent::RamSelfTest.id(), &test[..]),
            (AuditEvent::BootCompleted.id(), &[][..]),
        ] {
            let other = match stream_of(id) {
                Stream::Audit => Stream::Log,
                Stream::Log => Stream::Audit,
            };
            assert_eq!(record_off(&witness, id, fields, other), Verdict::Pending);
        }
    }

    fn unsigned(key: &'static str, value: u64) -> Field<'static> {
        Field {
            key,
            value: FieldValue::UnsignedInt(value),
        }
    }

    fn self_test(verified: u64, unreachable: u64) -> [Field<'static>; 2] {
        [
            unsigned("verified_bytes", verified),
            unsigned("unreachable_bytes", unreachable),
        ]
    }

    #[test]
    fn passes_once_the_boot_has_completed_and_both_records_are_good() {
        let map = [unsigned("gigabytes", 8)];
        let test = self_test(1 << 30, 0);
        let completed = (AuditEvent::BootCompleted.id(), &[][..]);
        let tested = (AuditEvent::RamSelfTest.id(), &test[..]);
        for [(id, fields), (last, more)] in [[completed, tested], [tested, completed]] {
            let witness = DirectMap::<Sound>::new();
            for (id, fields) in [(KERNEL_BOOT_DIRECT_MAP, &map[..]), (id, fields)] {
                assert_eq!(record(&witness, id, fields), Verdict::Pending);
            }
            assert!(matches!(record(&witness, last, more), Verdict::Pass(_)));
        }
    }

    #[test]
    fn each_failure_is_its_own() {
        let floor = [unsigned("gigabytes", 4)];
        assert_eq!(
            record(&DirectMap::<Sound>::new(), KERNEL_BOOT_DIRECT_MAP, &floor),
            Verdict::Fail(Step::Floor)
        );
        let wide = [unsigned("gigabytes", 8)];
        assert_eq!(
            record(&DirectMap::<Broken>::new(), KERNEL_BOOT_DIRECT_MAP, &wide),
            Verdict::FailWith(Step::Structure, "broken")
        );
        for test in [self_test(1, 4096), self_test(0, 0)] {
            assert_eq!(
                record(
                    &DirectMap::<Sound>::new(),
                    AuditEvent::RamSelfTest.id(),
                    &test
                ),
                Verdict::Fail(Step::Unreached)
            );
        }
        assert_eq!(
            record(
                &DirectMap::<Sound>::new(),
                AuditEvent::BootCompleted.id(),
                &[]
            ),
            Verdict::Fail(Step::Ungraded)
        );
    }
}
