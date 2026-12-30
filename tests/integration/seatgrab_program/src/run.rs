//! The `Run` entry point of the `seatgrab` fixture: ask for the boot seat until it
//! is given or the login session ends.

#![cfg_attr(all(freestanding, feature = "program"), no_std)]
#![cfg_attr(all(freestanding, feature = "program"), no_main)]
#![deny(missing_docs)]

#[cfg(all(freestanding, feature = "program"))]
mod program {
    use tairix_abi::seat::SEAT_PRIMARY;
    use tairix_abi::Errno;
    use tairix_log::{log, Event, Field, FieldValue, Level};
    use tairix_rt::LogSink;
    use tairix_test_seatgrab::{REFUSED_EVENT, REFUSED_MESSAGE};

    /// How long the program rests between two claims: many to a login screen's
    /// bring-up, and few enough that the kernel's record of each refusal does not
    /// drown the transcript.
    const REST_NS: u64 = 20_000_000;

    /// `1` once the screen was taken, which the vertical fails on from the kernel's
    /// own record of the call.
    fn main() -> i32 {
        let mut refused_before = false;
        loop {
            let taken = tairix_rt::display_acquire(SEAT_PRIMARY);
            if taken > 0 {
                return 1;
            }
            if !refused_before {
                refused_before = true;
                log(
                    &LogSink,
                    &Event {
                        level: Level::Info,
                        id: REFUSED_EVENT,
                        message: REFUSED_MESSAGE,
                        fields: &[Field {
                            key: "error",
                            value: FieldValue::Error(Errno::from_syscall(taken)),
                        }],
                    },
                );
            }
            tairix_rt::park_ns(REST_NS);
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(all(freestanding, feature = "program")))]
fn main() {}
