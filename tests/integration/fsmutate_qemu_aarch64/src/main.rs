//! `plans/NEW-FILEMANAGER.md` FM9 QEMU integration test: a user's own pointer
//! gestures mutate the filesystem, and the kernel's audit trail records it.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_boot_chassis::{Level, NoFailure, Stream, Verdict, Witness};
    use tairix_itest_witness::field_str;
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;
    use tairix_test_fsmutate_qemu_aarch64::{CREATED_LEAF, MKDIR_OP};

    /// Passes on the kernel's record of a directory created as [`CREATED_LEAF`].
    struct NewFolder;

    impl NewFolder {
        /// The one witness of its kind.
        const fn new() -> Self {
            Self
        }
    }

    impl Witness for NewFolder {
        type Step = NoFailure;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
            if stream != Stream::Audit {
                return Verdict::Pending;
            }
            if event.id == AuditEvent::FsNodeMutated.id()
                && field_str(event, "op") == Some(MKDIR_OP)
                && field_str(event, "path").is_some_and(|path| path.ends_with(CREATED_LEAF))
            {
                Verdict::Pass("the New Folder gesture reached the audit trail")
            } else {
                Verdict::Pending
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(NewFolder, Level::Debug);
}

#[cfg(not(itest_aarch64))]
fn main() {}
