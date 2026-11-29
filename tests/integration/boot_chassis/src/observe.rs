//! The sinks the boot writes its streams to.

use tairix_itest_port_kernel::{fail, fail_with, pass, SERIAL_SINK};
use tairix_log::{Event, Field, FieldValue, Sink};

use crate::{Stream, Verdict, Witness};

/// The sink one of the boot's streams is written to. The witness judges each
/// record before it reaches the console, so no line the runner acts on can
/// precede what it attests; the verdict is acted on once the record is in the
/// transcript.
pub struct Observed<W: 'static> {
    witness: &'static W,
    stream: Stream,
}

impl<W> Observed<W> {
    /// The audit stream's sink, judged by `witness`.
    pub const fn audit(witness: &'static W) -> Self {
        Self {
            witness,
            stream: Stream::Audit,
        }
    }

    /// The diagnostic stream's sink, judged by `witness`.
    pub const fn log(witness: &'static W) -> Self {
        Self {
            witness,
            stream: Stream::Log,
        }
    }
}

impl<W: Witness> Sink for Observed<W> {
    fn write_event(&self, event: &Event<'_>) {
        let verdict = self.witness.observe(event, self.stream);
        SERIAL_SINK.write_event(event);
        match verdict {
            Verdict::Pending => {}
            Verdict::Pass(reason) => pass(reason),
            Verdict::Fail(step) => fail(step),
            Verdict::FailWith(step, reason) => fail_with(
                step,
                Field {
                    key: "reason",
                    value: FieldValue::Str(reason),
                },
            ),
        }
    }
}
