//! What a witness answers.

use core::num::NonZeroU16;

use tairix_itest_finisher::FailurePoint;
use tairix_itest_witness::FixtureExit;
pub use tairix_itest_witness::Stream;
use tairix_log::Event;

/// What a witness concludes from a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict<S> {
    /// Nothing yet decides the run.
    Pending,
    /// The run passed, for this reason.
    Pass(&'static str),
    /// The run failed at this point.
    Fail(S),
    /// The run failed at this point, for this reason.
    FailWith(S, &'static str),
}

/// A vertical's judgement over the records the boot emits, each handed over
/// once, on the CPU that emitted it, with the stream it was written to: a
/// record the kernel attests is judged only off the audit stream, where no
/// process can forge one. Records from different CPUs may arrive together;
/// the first verdict reported is the run's.
pub trait Witness: Sync {
    /// Where the run can fail.
    type Step: FailurePoint;

    /// What `event`, written to `stream` after every record its CPU wrote
    /// before it, decides.
    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Self::Step>;
}

/// The step of a witness that only ever passes: a run it cannot pass ends on
/// the runner's deadline instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoFailure {}

impl FailurePoint for NoFailure {
    fn code(self) -> NonZeroU16 {
        match self {}
    }

    fn describe(self) -> &'static str {
        match self {}
    }
}

/// A scripted vertical passes on the login shell's exit after its fixture's;
/// a failing fixture parks, so the run ends on the runner's deadline.
impl Witness for FixtureExit {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream == Stream::Audit && self.passed(event) {
            Verdict::Pass("the login shell exited after the fixture")
        } else {
            Verdict::Pending
        }
    }
}

/// The witness of a run no record decides: the harness judges it from the
/// transcript and its link peer, or a hook the vertical installs ends it.
pub struct Unjudged;

impl Unjudged {
    /// The one witness of its kind.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for Unjudged {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for Unjudged {
    type Step = NoFailure;

    fn observe(&self, _event: &Event<'_>, _stream: Stream) -> Verdict<NoFailure> {
        Verdict::Pending
    }
}
