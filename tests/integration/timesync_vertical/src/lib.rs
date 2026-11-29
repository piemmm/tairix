//! The time verticals (`plans/TIMESYNC.md`), judged over the production boot:
//! which reading the wall clock was set from.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, Ordering};

use tairix_itest_boot_chassis::{NoFailure, Stream, Verdict, Witness};
use tairix_itest_witness::{field_i64, field_str};
use tairix_log::Event;
use tairix_timesync::events::{CLOCK_SET, NETWORK_TIME_CHANGED, RTC_CLOCK_SET};

/// The instant a clock-setting record applied.
fn applied(event: &Event<'_>) -> Option<i64> {
    field_i64(event, "wall_secs")
}

/// Passes once the boot sets the wall clock from the planted real-time
/// clock's reading.
pub struct RtcClockSet;

impl RtcClockSet {
    /// The one witness of its kind.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for RtcClockSet {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for RtcClockSet {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Log {
            return Verdict::Pending;
        }
        if event.id == RTC_CLOCK_SET
            && applied(event).is_some_and(tairix_test_rtc_fixture::reading_is_from_fixture)
        {
            Verdict::Pass("the wall clock was set from the planted real-time clock")
        } else {
            Verdict::Pending
        }
    }
}

/// Passes once `timed` sets the wall clock from the fixture server's sample.
/// The server answers each request with a spoof first, so a clock that took
/// it lands a million seconds away, and one that let it end the transaction
/// is never set: only the sample's instant passes.
pub struct NtpClockSet;

impl NtpClockSet {
    /// The one witness of its kind.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for NtpClockSet {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for NtpClockSet {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Log {
            return Verdict::Pending;
        }
        if event.id == CLOCK_SET
            && applied(event).is_some_and(tairix_test_netstack_wire::applied_is_fixture_sample)
        {
            Verdict::Pass("timed set the wall clock from the fixture server's sample")
        } else {
            Verdict::Pending
        }
    }
}

/// [`NtpClockSet`], counting only a clock set after `timed` has recorded
/// network time switched off: one set before the switch reached it proves
/// nothing about the switch.
pub struct NetworkTimeSwitched {
    off: AtomicBool,
}

impl NetworkTimeSwitched {
    /// Network time not yet seen switched off.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            off: AtomicBool::new(false),
        }
    }
}

impl Default for NetworkTimeSwitched {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for NetworkTimeSwitched {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Log {
            return Verdict::Pending;
        }
        if event.id == NETWORK_TIME_CHANGED && field_str(event, "network") == Some("off") {
            self.off.store(true, Ordering::Release);
            return Verdict::Pending;
        }
        if self.off.load(Ordering::Acquire) {
            NtpClockSet.observe(event, stream)
        } else {
            Verdict::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_log::{EventId, Field, FieldValue, Level};

    fn set(id: EventId, secs: i64, run: impl FnOnce(&Event<'_>)) {
        let fields = [Field {
            key: "wall_secs",
            value: FieldValue::SignedInt(secs),
        }];
        run(&Event {
            level: Level::Info,
            id,
            message: "",
            fields: &fields,
        });
    }

    fn switched(network: &'static str, run: impl FnOnce(&Event<'_>)) {
        let fields = [Field {
            key: "network",
            value: FieldValue::Str(network),
        }];
        run(&Event {
            level: Level::Info,
            id: NETWORK_TIME_CHANGED,
            message: "",
            fields: &fields,
        });
    }

    const SAMPLE: i64 = tairix_test_netstack_wire::NTP_FIXTURE_SECS;

    #[test]
    fn the_rtc_witness_passes_only_on_the_planted_reading() {
        let witness = RtcClockSet::new();
        set(RTC_CLOCK_SET, 0, |e| {
            assert_eq!(witness.observe(e, Stream::Log), Verdict::Pending);
        });
        set(CLOCK_SET, tairix_test_rtc_fixture::RTC_BASE_SECS, |e| {
            assert_eq!(
                witness.observe(e, Stream::Log),
                Verdict::Pending,
                "another record"
            );
        });
        set(RTC_CLOCK_SET, tairix_test_rtc_fixture::RTC_BASE_SECS, |e| {
            assert!(matches!(witness.observe(e, Stream::Log), Verdict::Pass(_)));
        });
    }

    #[test]
    fn the_ntp_witness_rejects_the_spoof_and_passes_on_the_sample() {
        let witness = NtpClockSet::new();
        set(CLOCK_SET, tairix_test_netstack_wire::NTP_SPOOF_SECS, |e| {
            assert_eq!(witness.observe(e, Stream::Log), Verdict::Pending);
        });
        set(CLOCK_SET, SAMPLE, |e| {
            assert!(matches!(witness.observe(e, Stream::Log), Verdict::Pass(_)));
        });
    }

    #[test]
    fn the_switch_witness_counts_only_a_clock_set_after_network_time_went_off() {
        let witness = NetworkTimeSwitched::new();
        set(CLOCK_SET, SAMPLE, |e| {
            assert_eq!(
                witness.observe(e, Stream::Log),
                Verdict::Pending,
                "before the switch"
            );
        });
        switched("on", |e| {
            assert_eq!(witness.observe(e, Stream::Log), Verdict::Pending);
        });
        set(CLOCK_SET, SAMPLE, |e| {
            assert_eq!(
                witness.observe(e, Stream::Log),
                Verdict::Pending,
                "on is not off"
            );
        });
        switched("off", |e| {
            assert_eq!(witness.observe(e, Stream::Log), Verdict::Pending);
        });
        set(CLOCK_SET, SAMPLE, |e| {
            assert!(matches!(witness.observe(e, Stream::Log), Verdict::Pass(_)));
        });
    }
}
