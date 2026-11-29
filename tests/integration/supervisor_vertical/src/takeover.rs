//! The witness and the console it reports to.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_kernel_core::AuditEvent;
use tairix_log::Event;
use tairix_supervisor::Report;

tairix_itest_finisher::failure_table! {
    /// Why the memtest-takeover vertical failed.
    pub enum Step {
        /// The test handed the machine back: the port refused the takeover,
        /// or the boot published no Supervisor.
        Refused = 1 => "the machine takeover was refused",
        /// A secondary the run starts was not online by the takeover.
        Peers = 2 => "a secondary was not online when the takeover began",
    }
}

/// The Supervisor's report, straight to the console.
struct Console;

impl Report for Console {
    fn write_bytes(&mut self, bytes: &[u8]) {
        tairix_itest_port_kernel::write_console(bytes);
    }
}

/// Runs the whole-memory test on the boot CPU once the boot has started every
/// secondary, so the takeover must stop each one; it never returns, so a test
/// that does fails the run.
pub struct MemtestTakeover {
    secondaries: u32,
    online: AtomicU32,
    booted: AtomicBool,
    started: AtomicBool,
}

impl MemtestTakeover {
    /// The test on a machine the boot starts no secondary on.
    #[must_use]
    pub const fn new() -> Self {
        Self::after(0)
    }

    /// The test once `secondaries` are online.
    #[must_use]
    pub const fn after(secondaries: u32) -> Self {
        Self {
            secondaries,
            online: AtomicU32::new(0),
            booted: AtomicBool::new(false),
            started: AtomicBool::new(false),
        }
    }
}

impl Default for MemtestTakeover {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for MemtestTakeover {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        if stream != Stream::Audit {
            return Verdict::Pending;
        }
        if event.id == AuditEvent::SecondaryCpuOnline.id() {
            self.online.fetch_add(1, Ordering::AcqRel);
            return Verdict::Pending;
        }
        if event.id == AuditEvent::BootCompleted.id() {
            self.booted.store(true, Ordering::Release);
            return Verdict::Pending;
        }
        // The boot CPU selects its routines once every secondary it started
        // came online or was given up on.
        if event.id != AuditEvent::CpuOpsRoutineSelected.id()
            || !self.booted.load(Ordering::Acquire)
            || self.started.swap(true, Ordering::AcqRel)
        {
            return Verdict::Pending;
        }
        if self.online.load(Ordering::Acquire) != self.secondaries {
            return Verdict::Fail(Step::Peers);
        }
        if let Some(system) = tairix_kernel_core::supervisor_system() {
            system.memtest_takeover(&mut Console);
        }
        Verdict::Fail(Step::Refused)
    }
}
