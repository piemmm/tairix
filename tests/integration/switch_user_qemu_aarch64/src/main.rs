//! QEMU integration vertical: **switching user and back**, with a program of the
//! session left behind trying to take the screen all the while
//! (`plans/NEW-DESKTOP-LOGIN.md` G7.2, `plans/DISPLAY.md` D14).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_abi::Errno;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_desktop_witness::{login_screen_up, text_on_screen};
    use tairix_itest_witness::{field_str, field_u64, rejected, SYSCALL_INVOKED};
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;
    use tairix_test_seatgrab::COMMAND;
    use tairix_test_switch_user_qemu_aarch64::{Given, Turns};

    tairix_itest_finisher::failure_table! {
        /// Where the switch failed.
        pub enum Step {
            /// The session's own program got the screen.
            Taken = 1 => "a program of the session took the screen it was not given",
            /// The screen went to somebody whose turn it was not.
            OutOfTurn = 2 => "the login service gave the screen out of turn",
            /// The program never asked while the session was off the screen.
            Untested = 3 => "no claim was made on the screen while the session was off it",
            /// Something written between two of them put the text console up.
            TextShown = 4 => "the text console had the screen between a login screen and a desktop",
        }
    }

    /// Passes on the login screen that follows the log-out.
    struct SwitchUser {
        turns: Turns,
    }

    impl SwitchUser {
        const fn new() -> Self {
            Self {
                turns: Turns::new(),
            }
        }
    }

    /// Whom `event`, a record of the seat given, says it went to.
    fn given(event: &Event<'_>) -> Option<Given> {
        let task = field_u64(event, "task");
        match (field_str(event, "to")?, task) {
            ("process", Some(task)) => Some(Given::Process(task)),
            ("session", Some(task)) => Some(Given::Session(task)),
            ("nobody", _) => Some(Given::Nobody),
            _ => None,
        }
    }

    impl Witness for SwitchUser {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            match stream {
                Stream::Audit if event.id == AuditEvent::SeatGiven.id() => {
                    if given(event).is_none_or(|given| !self.turns.note(given)) {
                        return Verdict::Fail(Step::OutOfTurn);
                    }
                }
                Stream::Audit if field_str(event, "comm") == Some(COMMAND) => {
                    if rejected(event, "display_acquire", Errno::PermissionDenied) {
                        self.turns.note_refusal();
                    } else if event.id == SYSCALL_INVOKED
                        && field_str(event, "sc") == Some("display_acquire")
                    {
                        return Verdict::Fail(Step::Taken);
                    }
                }
                Stream::Log if text_on_screen(event) && self.turns.begun() => {
                    return Verdict::Fail(Step::TextShown);
                }
                Stream::Log if login_screen_up(event) && self.turns.finished() => {
                    return if self.turns.tested() {
                        Verdict::Pass(
                            "switched away and back, and only those given the screen had it",
                        )
                    } else {
                        Verdict::Fail(Step::Untested)
                    };
                }
                Stream::Audit | Stream::Log => {}
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(SwitchUser, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
