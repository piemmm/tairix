//! `plans/FIX-STALLTRACE.md` QEMU integration test: boot the production
//! aarch64 `tairix-kernel` pipeline with the debug image's diagnostics on,
//! provoke one frame-budget overrun from a planted fixture, and prove the
//! kernel's report names the blocking call and carries a live user backtrace.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

/// What judging a `TaskLatencyOverrun` record came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Assessment {
    /// The record carries everything the facility promises.
    Accepted,
    /// No `blocked_in` or no `blocked_in_ms`: the report named no syscall that spent the budget.
    NoBlockingCall,
    /// `blocked_in_ms` is below the budget: an incidental overrun, not the fixture's stall.
    StallTooShort,
    /// `sampled` is not `blocking`: the frame is not the blocking call's own.
    WrongProvenance,
    /// No `pc`, or one that is not load-relative.
    NoRelativePc,
    /// No `bt`, or one that is not load-relative: the user-stack walk read no chain.
    NoBacktrace,
}

/// Judge one overrun record's rendered fields against the budget the same record reported.
#[must_use]
pub fn assess(
    blocked_in: Option<&str>,
    blocked_in_ms: Option<u64>,
    budget_ms: u64,
    sampled: Option<&str>,
    pc: Option<&str>,
    bt: Option<&str>,
) -> Assessment {
    let (Some(_), Some(stall_ms)) = (blocked_in, blocked_in_ms) else {
        return Assessment::NoBlockingCall;
    };
    if stall_ms < budget_ms {
        return Assessment::StallTooShort;
    }
    if sampled != Some("blocking") {
        return Assessment::WrongProvenance;
    }
    // The `+0x` marker is what distinguishes a load-relative offset from an
    // absolute address, so its absence is a leak, not a formatting nit.
    if !pc.is_some_and(|pc| pc.starts_with("+0x")) {
        return Assessment::NoRelativePc;
    }
    if !bt.is_some_and(|bt| bt.starts_with("+0x")) {
        return Assessment::NoBacktrace;
    }
    Assessment::Accepted
}

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, field_u64, FixtureExit};
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;
    use tairix_test_stalltrace::COMMAND;

    use super::{assess, Assessment};

    tairix_itest_finisher::failure_table! {
        /// Why the stall-trace vertical failed.
        pub enum Step {
            /// An overrun record carried no `budget_ms` to judge the stall against.
            NoBudget = 1 => "an overrun record carried no budget",
            /// The report named no syscall that spent the budget.
            NoBlockingCall = 2 => "the overrun report named no blocking call",
            /// The report describes an incidental overrun, not the fixture's stall.
            StallTooShort = 3 => "the reported stall is shorter than the budget",
            /// The frame is not the blocking call's own.
            WrongProvenance = 4 => "the reported frame is not the blocking call's",
            /// No program counter, or one that escaped absolute.
            NoRelativePc = 5 => "the overrun report carried no load-relative pc",
            /// The user-stack walk produced no frame.
            NoBacktrace = 6 => "the overrun report carried no load-relative backtrace",
        }
    }

    /// The step a refused overrun record fails at; `None` for an accepted one.
    const fn refusal(assessment: Assessment) -> Option<Step> {
        match assessment {
            Assessment::Accepted => None,
            Assessment::NoBlockingCall => Some(Step::NoBlockingCall),
            Assessment::StallTooShort => Some(Step::StallTooShort),
            Assessment::WrongProvenance => Some(Step::WrongProvenance),
            Assessment::NoRelativePc => Some(Step::NoRelativePc),
            Assessment::NoBacktrace => Some(Step::NoBacktrace),
        }
    }

    /// Passes on the shell's exit after an accepted overrun report; fails on a refused report.
    struct StallTrace {
        /// An accepted overrun record has arrived.
        overrun_seen: AtomicBool,
        /// The run's end: the fixture's exit, then the shell's.
        end: FixtureExit,
    }

    impl StallTrace {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                overrun_seen: AtomicBool::new(false),
                end: FixtureExit::new(&[COMMAND]),
            }
        }
    }

    impl Witness for StallTrace {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            // The kernel reports an overrun on the log stream; every syscall record is audited.
            if stream == Stream::Log && event.id == AuditEvent::TaskLatencyOverrun.id() {
                // Against the budget the record itself reports, not a constant restated here.
                let Some(budget_ms) = field_u64(event, "budget_ms") else {
                    return Verdict::Fail(Step::NoBudget);
                };
                let assessment = assess(
                    field_str(event, "blocked_in"),
                    field_u64(event, "blocked_in_ms"),
                    budget_ms,
                    field_str(event, "sampled"),
                    field_str(event, "pc"),
                    field_str(event, "bt"),
                );
                // A report that arrives wrong is its own defect, not a timeout.
                if let Some(step) = refusal(assessment) {
                    return Verdict::Fail(step);
                }
                self.overrun_seen.store(true, Ordering::Release);
            }
            if stream == Stream::Audit
                && self.end.passed(event)
                && self.overrun_seen.load(Ordering::Acquire)
            {
                Verdict::Pass("a whole overrun report preceded the shell's exit")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(StallTrace, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}

#[cfg(test)]
mod tests {
    use super::{assess, Assessment};

    /// The budget every case below is judged against, in milliseconds.
    const BUDGET_MS: u64 = 250;

    /// A complete record — the one the facility promises — is accepted.
    #[test]
    fn a_complete_overrun_record_is_accepted() {
        assert_eq!(
            assess(
                Some("waitset_wait"),
                Some(500),
                BUDGET_MS,
                Some("blocking"),
                Some("+0x0000000000004a1c"),
                Some("+0x0000000000001220,+0x00000000000008f0"),
            ),
            Assessment::Accepted
        );
    }

    /// Each missing or wrong piece is named distinctly, so a failing run
    /// says which part of the facility broke rather than only that it did.
    #[test]
    fn every_missing_piece_is_named_distinctly() {
        let complete = (
            Some("waitset_wait"),
            Some(500u64),
            Some("blocking"),
            Some("+0x0000000000004a1c"),
            Some("+0x0000000000001220"),
        );
        assert_eq!(
            assess(None, complete.1, BUDGET_MS, complete.2, complete.3, complete.4),
            Assessment::NoBlockingCall
        );
        assert_eq!(
            assess(complete.0, None, BUDGET_MS, complete.2, complete.3, complete.4),
            Assessment::NoBlockingCall,
            "a named call with no duration is as unusable as no name"
        );
        assert_eq!(
            assess(
                complete.0,
                Some(BUDGET_MS - 1),
                BUDGET_MS,
                complete.2,
                complete.3,
                complete.4
            ),
            Assessment::StallTooShort
        );
        assert_eq!(
            assess(
                complete.0,
                complete.1,
                BUDGET_MS,
                Some("running"),
                complete.3,
                complete.4
            ),
            Assessment::WrongProvenance
        );
        assert_eq!(
            assess(complete.0, complete.1, BUDGET_MS, complete.2, None, complete.4),
            Assessment::NoRelativePc
        );
        assert_eq!(
            assess(complete.0, complete.1, BUDGET_MS, complete.2, complete.3, None),
            Assessment::NoBacktrace
        );
    }

    /// An address without the `+0x` marker is an absolute one, which the
    /// record must never carry — so it is refused rather than accepted as a
    /// formatting variation.
    #[test]
    fn an_absolute_address_is_refused_not_tolerated() {
        assert_eq!(
            assess(
                Some("waitset_wait"),
                Some(500),
                BUDGET_MS,
                Some("blocking"),
                Some("0xffff000000004a1c"),
                Some("+0x0000000000001220"),
            ),
            Assessment::NoRelativePc
        );
        assert_eq!(
            assess(
                Some("waitset_wait"),
                Some(500),
                BUDGET_MS,
                Some("blocking"),
                Some("+0x0000000000004a1c"),
                Some("0xffff000000001220"),
            ),
            Assessment::NoBacktrace
        );
    }

    /// A stall exactly at the budget is the boundary the kernel reports on,
    /// so it must be accepted rather than treated as short.
    #[test]
    fn a_stall_exactly_at_the_budget_is_the_provoked_one() {
        assert_eq!(
            assess(
                Some("waitset_wait"),
                Some(BUDGET_MS),
                BUDGET_MS,
                Some("blocking"),
                Some("+0x0"),
                Some("+0x0"),
            ),
            Assessment::Accepted
        );
    }
}
