//! The witness every Venus vertical's kernel observes the production boot
//! with: the Venus check's verdict, held to what the board the binary boots
//! must do with the GPU — serve its channel, or refuse it, audited, to a node
//! no unit translates on a platform declaring one.

use core::sync::atomic::{AtomicBool, Ordering};

use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_witness::field_str;
use tairix_kernel_core::iommu::DmaPath;
use tairix_kernel_core::AuditEvent;
use tairix_log::Event;
use tairix_test_venus_check::{FAILED, PASSED, UNSERVED};

tairix_itest_finisher::failure_table! {
    /// Why a Venus vertical failed.
    pub enum Step {
        /// The check recorded a failure.
        Check = 1 => "the Venus check failed",
        /// The check passed on a board that must refuse the GPU's channel.
        Served = 2 => "the GPU was served on a board whose unit translates no PCI function",
        /// The check reported the GPU unserved on a board that must serve it.
        Unserved = 3 => "the GPU went unserved on a board that must serve it",
        /// The check reported the GPU unserved with no refusal audited.
        Unaudited = 4 => "the GPU went unserved with no refusal audited for its node",
    }
}

/// The Venus check's verdict, held to whether the board serves the GPU.
pub struct GpuVerdict {
    served: bool,
    refusal_audited: AtomicBool,
}

impl GpuVerdict {
    /// Nothing seen yet, on a board that serves the GPU when `served`.
    #[must_use]
    pub const fn new(served: bool) -> Self {
        Self {
            served,
            refusal_audited: AtomicBool::new(false),
        }
    }
}

impl Witness for GpuVerdict {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        match stream {
            Stream::Audit => {
                if event.id == AuditEvent::DeviceChannelUnconfined.id()
                    && field_str(event, "dma") == Some(DmaPath::Untranslated.name())
                {
                    self.refusal_audited.store(true, Ordering::Release);
                }
                Verdict::Pending
            }
            Stream::Log if event.id == PASSED => {
                if self.served {
                    Verdict::Pass("the Venus check passed with the GPU served")
                } else {
                    Verdict::Fail(Step::Served)
                }
            }
            Stream::Log if event.id == UNSERVED => {
                if self.served {
                    Verdict::Fail(Step::Unserved)
                } else if self.refusal_audited.load(Ordering::Acquire) {
                    Verdict::Pass("the GPU's channel was refused, audited, and its 3D work ran")
                } else {
                    Verdict::Fail(Step::Unaudited)
                }
            }
            Stream::Log if event.id == FAILED => Verdict::Fail(Step::Check),
            Stream::Log => Verdict::Pending,
        }
    }
}
