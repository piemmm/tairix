//! `plans/ALIAS.md` acceptance QEMU integration test: on the production
//! aarch64 boot, the shell's value pipe reads a value-backed resource
//! reference end to end while the kernel still refuses the write direction.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_abi::Errno;
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::{field_str, rejected, SYSCALL_INVOKED};
    use tairix_log::Event;

    /// Passes on the first audited `exit` after `resource_open` refused a value write.
    struct ValuePipe {
        /// `resource_open` has refused a write with `NotSupported`.
        write_refused: AtomicBool,
    }

    impl ValuePipe {
        /// Nothing seen yet.
        const fn new() -> Self {
            Self {
                write_refused: AtomicBool::new(false),
            }
        }
    }

    impl Witness for ValuePipe {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            // The refusal only arms: ending the run inside the syscall would leave the shell's
            // message and the script's last line owed.
            if rejected(event, "resource_open", Errno::NotSupported) {
                self.write_refused.store(true, Ordering::Release);
            } else if event.id == SYSCALL_INVOKED
                && field_str(event, "sc") == Some("exit")
                && self.write_refused.load(Ordering::Acquire)
            {
                return Verdict::Pass("an exit followed the refused value write");
            }
            Verdict::Pending
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(ValuePipe, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
