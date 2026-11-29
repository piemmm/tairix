//! The controls a port holds and the run.

use tairix_itest_port_kernel::{fail, pass};

tairix_itest_finisher::failure_table! {
    /// Why the user-counters vertical failed.
    pub enum Step {
        /// The CPU lacks counters the run opens.
        Absent = 1 => "the CPU lacks the counters the run opens",
        /// Opening the controls did not take.
        Open = 2 => "the counter controls would not open",
        /// The port refused to hold the CPU.
        Hold = 3 => "the CPU refused its hold",
        /// The hold left a counter open to user code.
        Closed = 4 => "the hold left a counter open to user code",
    }
}

/// A port's controls over the counters user code may read.
pub trait Controls {
    /// The controls, as the run reads them back.
    type Reading: PartialEq;
    /// Every counter open to user code.
    const OPEN: Self::Reading;
    /// Every counter closed to user code.
    const CLOSED: Self::Reading;

    /// Open every counter to user code, which this kernel never enters.
    ///
    /// # Errors
    ///
    /// [`Step::Absent`] when the CPU lacks counters the run opens.
    fn open() -> Result<(), Step>;

    /// The controls as they stand.
    fn read() -> Self::Reading;

    /// Have the port hold the CPU, as it does before user code first runs;
    /// false when it refuses.
    fn hold() -> bool;
}

/// Open `C`'s counters to user code, have the port hold the CPU, and read
/// every one back closed.
pub fn run<C: Controls>() -> ! {
    let held = C::open().and_then(|()| {
        if C::read() != C::OPEN {
            Err(Step::Open)
        } else if !C::hold() {
            Err(Step::Hold)
        } else if C::read() != C::CLOSED {
            Err(Step::Closed)
        } else {
            Ok(())
        }
    });
    match held {
        Ok(()) => pass("the hold closed every counter to user code"),
        Err(step) => fail(step),
    }
}
