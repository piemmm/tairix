//! The INT 23h and INT 24h handlers more than one utility installs.

use crate::dos::program::{Flow, Id, Program, Routine};
use crate::frames::{locals, Outcome};

locals! {
    /// INT 23h while a utility runs that must not be broken into: ignored,
    /// the call it broke carried on.
    pub struct IgnoreBreak {}
}

impl Routine for IgnoreBreak {
    const ID: Id = Id::IgnoreBreak;

    fn step(&mut self, _p: &mut Program<'_, '_>, _phase: &mut u8, _child: Outcome) -> Flow {
        Flow::Return(Ok(0))
    }
}

locals! {
    /// INT 23h while a utility runs whose work a break ends: the work is
    /// abandoned, its main routine resuming broken to end it as it would.
    pub struct AbandonOnBreak {}
}

impl Routine for AbandonOnBreak {
    const ID: Id = Id::AbandonOnBreak;

    fn step(&mut self, p: &mut Program<'_, '_>, _phase: &mut u8, _child: Outcome) -> Flow {
        p.abandon()
    }
}

locals! {
    /// INT 24h while a utility runs that says itself what failed, answered
    /// as [`Program::fail_critical`] answers it.
    pub struct FailCritical {}
}

impl Routine for FailCritical {
    const ID: Id = Id::FailCritical;

    fn step(&mut self, p: &mut Program<'_, '_>, _phase: &mut u8, _child: Outcome) -> Flow {
        p.fail_critical();
        Flow::Return(Ok(0))
    }
}
