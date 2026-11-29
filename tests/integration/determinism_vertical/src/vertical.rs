//! The claim a determinism vertical makes, and the run that judges it.

use core::fmt::{Debug, Write as _};

use tairix_inline::ArrayString;
use tairix_itest_port_kernel::{fail, fail_with, note, pass, NOTED, SERIAL_SINK};
use tairix_log::{log, Event, Field, FieldValue, Level};

/// The most of a refusal the failure says; a longer one is cut short.
const REFUSAL_BYTES: usize = 128;

tairix_itest_finisher::failure_table! {
    /// Why a determinism vertical failed.
    enum Step {
        /// The workload could not run; what stopped it is beside the code.
        Refused = 1 => "the workload could not run as the claim requires",
        /// The digest differs from the constant.
        Digest = 2 => "the digest differs from the constant every target asserts",
    }
}

/// A workload whose digest every target must fold to the same constant.
pub trait Claim {
    /// What the workload is, said as the run starts.
    const WORKLOAD: &'static str;
    /// The constant the digest must equal, which the host suite and every
    /// other target assert.
    const DIGEST: u64;
    /// Why the workload could not run as the claim requires.
    type Refusal: Debug;

    /// Run the workload and fold it into its digest, or say why it could not
    /// run.
    fn fold() -> Result<u64, Self::Refusal>;
}

/// Fold `C`'s workload and pass only if its digest equals [`Claim::DIGEST`].
pub fn run<C: Claim>() -> ! {
    note(C::WORKLOAD);
    let produced = match C::fold() {
        Ok(produced) => produced,
        Err(refusal) => refused(&refusal),
    };
    let agrees = produced == C::DIGEST;
    // Both values whatever the outcome: a pass stays checkable and a mismatch
    // names its divergence.
    log(
        &SERIAL_SINK,
        &Event {
            level: if agrees { Level::Info } else { Level::Error },
            id: NOTED,
            message: "the digest folded, beside the constant it must equal",
            fields: &[
                Field {
                    key: "produced",
                    value: FieldValue::UnsignedInt(produced),
                },
                Field {
                    key: "expected",
                    value: FieldValue::UnsignedInt(C::DIGEST),
                },
            ],
        },
    );
    if agrees {
        pass("the digest equals the constant every target asserts")
    } else {
        fail(Step::Digest)
    }
}

/// Fail at the refusal's step, saying what was refused beside the code.
fn refused(refusal: &impl Debug) -> ! {
    let mut said = ArrayString::<REFUSAL_BYTES>::new();
    // A refusal longer than the string is said as far as it fits.
    let _ = write!(said, "{refusal:?}");
    fail_with(
        Step::Refused,
        Field {
            key: "refusal",
            value: FieldValue::Str(said.as_str()),
        },
    )
}
