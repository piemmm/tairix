//! The guest: PASS once the demo has had its picture on screen whole in every state its
//! window is put through.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::SYSTEM_APPLICATION_STORE;
use tairix_appload::events::APP_LOADED;
use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
use tairix_itest_witness::{field_str, names_bundle};
use tairix_kernel_core::AuditEvent;
use tairix_log::{Event, EventId};
use tairix_test_daymark_qemu_aarch64::{APP_NAME, SHOWN};

include!(concat!(env!("OUT_DIR"), "/record.rs"));

tairix_itest_finisher::failure_table! {
    /// Where the run failed.
    pub enum Step {
        /// A program ended abnormally while the demo ran; the kernel's record before the
        /// verdict names its status.
        ExitedAbnormally = 1 => "a program exited with a nonzero status while the demo ran",
    }
}

/// Whether the demo has loaded, and how often its picture has come to be on screen.
struct DemoGate {
    loaded: AtomicBool,
    shown: AtomicU64,
}

impl DemoGate {
    /// No witness latched.
    const fn new() -> Self {
        Self {
            loaded: AtomicBool::new(false),
            shown: AtomicU64::new(0),
        }
    }
}

impl Witness for DemoGate {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        match stream {
            Stream::Audit if event.id == APP_LOADED => {
                let bundle = field_str(event, "bundle");
                if bundle.is_some_and(|it| names_bundle(it, SYSTEM_APPLICATION_STORE, APP_NAME)) {
                    self.loaded.store(true, Ordering::Release);
                }
                Verdict::Pending
            }
            Stream::Audit
                if event.id == AuditEvent::TaskExitedNonzero.id()
                    && self.loaded.load(Ordering::Acquire) =>
            {
                Verdict::Fail(Step::ExitedAbnormally)
            }
            Stream::Log if event.id == HELD_SHOWN => {
                if self.shown.fetch_add(1, Ordering::AcqRel) + 1 == SHOWN {
                    Verdict::Pass("the demo's picture came on screen whole in every state")
                } else {
                    Verdict::Pending
                }
            }
            _ => Verdict::Pending,
        }
    }
}

// The host waits on a `Debug` syscall record before typing the passphrase.
tairix_itest_boot_chassis::observed_kernel!(DemoGate, Level::Debug);
