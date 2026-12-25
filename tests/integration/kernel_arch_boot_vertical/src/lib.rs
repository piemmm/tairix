//! The production-boot vertical, on every port: the boot completes with every
//! CPU its production boot starts online, the kernel heap grows past its
//! bootstrap region, the fatal-fault slot is filled, and the port's own checks
//! of the booted kernel hold.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_kernel_core::AuditEvent;
use tairix_log::Event;
pub use tairix_test_kernel_arch_boot_wire::CPUS;

#[cfg(freestanding)]
mod production;
#[cfg(freestanding)]
pub use production::Production;

tairix_itest_finisher::failure_table! {
    /// Where a production boot failed its checks.
    pub enum Step {
        /// The heap could not grow.
        HeapGrowth = 1 => "the kernel heap could not grow past its bootstrap region",
        /// The fatal-fault slot was empty.
        FaultHandler = 2 => "boot left the fatal-fault slot empty",
        /// A secondary CPU would not start.
        SecondaryStart = 3 => "a secondary CPU could not be started",
        /// The framebuffer console never took the console over.
        VideoInactive = 4 => "boot completed with the framebuffer boot console inactive",
        /// The boot's record of its protections was missing or wrong.
        ProtectionsRecord = 5 => "the boot did not record its protections as the run models them",
        /// The kernel holds its CPUs to other protections than modelled.
        ProtectionsInForce = 6 =>
            "the kernel holds its CPUs to other protections than the run models",
        /// The boot CPU is not held as modelled.
        BootCpuHeld = 7 => "the boot CPU is not held to the protections the run models",
        /// A secondary CPU is not held as modelled.
        SecondaryHeld = 8 => "a secondary CPU is not held to the protections the run models",
        /// The heap kept the arena boot reserved for it.
        HeapArena = 9 => "the kernel heap kept the whole bootstrap arena",
    }
}

/// A port's run, and its own checks of the booted kernel.
pub trait Port: Sync {
    /// The secondary CPUs its production boot starts: [`CPUS`] less the boot
    /// CPU where the boot starts every CPU the run gives it, none where it runs
    /// the boot CPU alone.
    const SECONDARIES: u32;

    /// Read `event`, a record the kernel wrote to its diagnostic stream before
    /// the boot completed.
    fn diagnostic(&self, _event: &Event<'_>) {}

    /// The boot CPU's checks of the booted kernel, as the boot completes.
    fn booted(&self) -> Result<(), Step> {
        Ok(())
    }

    /// A secondary CPU's checks of itself, as it comes online.
    fn online(&self) -> Result<(), Step> {
        Ok(())
    }
}

/// What the kernel must show of itself once its boot completes.
pub trait KernelChecks: Sync {
    /// The first check that fails, or `Ok`.
    fn booted(&self) -> Result<(), Step>;
}

/// A port whose production boot runs its boot CPU alone and asks nothing of
/// its own: x86_64 until `plans/ARCHSUPPORT.md` A10.
pub struct BootCpuAlone;

impl Port for BootCpuAlone {
    const SECONDARIES: u32 = 0;
}

/// Passes once the boot completes with the port's and the kernel's checks
/// held and every secondary CPU online.
pub struct BootCompleted<P, K> {
    port: P,
    kernel: K,
    /// The boot's completion arrived: its checks ran, or are running.
    completed: AtomicBool,
    /// The boot's checks held.
    booted: AtomicBool,
    /// The secondary CPUs that came online.
    online: AtomicU32,
}

impl<P, K> BootCompleted<P, K> {
    /// Nothing in yet, on `port`'s board, the kernel answering `kernel`'s
    /// checks.
    #[must_use]
    pub const fn new(port: P, kernel: K) -> Self {
        Self {
            port,
            kernel,
            completed: AtomicBool::new(false),
            booted: AtomicBool::new(false),
            online: AtomicU32::new(0),
        }
    }
}

impl<P: Port, K: KernelChecks> BootCompleted<P, K> {
    /// What `event`, an audit record, decides.
    fn audit(&self, event: &Event<'_>) -> Verdict<Step> {
        if event.id == AuditEvent::BootCompleted.id() {
            if self.completed.swap(true, Ordering::SeqCst) {
                return Verdict::Pending;
            }
            if let Err(step) = self.port.booted().and_then(|()| self.kernel.booted()) {
                return Verdict::Fail(step);
            }
            self.booted.store(true, Ordering::SeqCst);
        } else if event.id == AuditEvent::SecondaryCpuOnline.id() {
            // Written on the CPU it attests, so the port's check reads that CPU.
            if let Err(step) = self.port.online() {
                return Verdict::Fail(step);
            }
            self.online.fetch_add(1, Ordering::SeqCst);
        } else if event.id == AuditEvent::SecondaryCpuStartFailed.id() {
            return Verdict::Fail(Step::SecondaryStart);
        } else {
            return Verdict::Pending;
        }
        // Sequentially consistent: whichever of the two edges lands last sees
        // the other.
        if self.booted.load(Ordering::SeqCst)
            && self.online.load(Ordering::SeqCst) >= P::SECONDARIES
        {
            Verdict::Pass("the boot completed with every core online")
        } else {
            Verdict::Pending
        }
    }
}

impl<P: Port, K: KernelChecks> Witness for BootCompleted<P, K> {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        match stream {
            Stream::Audit => self.audit(event),
            Stream::Log => {
                // No process runs before the boot completes, so until then only
                // the kernel writes this stream.
                if !self.completed.load(Ordering::SeqCst) {
                    self.port.diagnostic(event);
                }
                Verdict::Pending
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::AtomicUsize;

    use tairix_log::{EventId, Level};

    use super::*;

    const COMPLETED: EventId = AuditEvent::BootCompleted.id();
    const ONLINE: EventId = AuditEvent::SecondaryCpuOnline.id();
    const START_FAILED: EventId = AuditEvent::SecondaryCpuStartFailed.id();

    fn record(id: EventId) -> Event<'static> {
        Event {
            level: Level::Info,
            id,
            message: "",
            fields: &[],
        }
    }

    /// A kernel whose checks answer `answer`, counting each run of them.
    struct Kernel {
        answer: Result<(), Step>,
        checked: AtomicUsize,
    }

    impl Kernel {
        fn answering(answer: Result<(), Step>) -> Self {
            Self {
                answer,
                checked: AtomicUsize::new(0),
            }
        }

        fn checks(&self) -> usize {
            self.checked.load(Ordering::Relaxed)
        }
    }

    impl KernelChecks for Kernel {
        fn booted(&self) -> Result<(), Step> {
            self.checked.fetch_add(1, Ordering::Relaxed);
            self.answer
        }
    }

    /// A port whose checks answer as given, counting the diagnostic records
    /// it reads.
    struct Board {
        booted: Result<(), Step>,
        online: Result<(), Step>,
        read: AtomicUsize,
    }

    impl Board {
        fn answering(booted: Result<(), Step>, online: Result<(), Step>) -> Self {
            Self {
                booted,
                online,
                read: AtomicUsize::new(0),
            }
        }

        fn reads(&self) -> usize {
            self.read.load(Ordering::Relaxed)
        }
    }

    impl Port for Board {
        const SECONDARIES: u32 = CPUS - 1;

        fn diagnostic(&self, _event: &Event<'_>) {
            self.read.fetch_add(1, Ordering::Relaxed);
        }

        fn booted(&self) -> Result<(), Step> {
            self.booted
        }

        fn online(&self) -> Result<(), Step> {
            self.online
        }
    }

    fn sound() -> BootCompleted<Board, Kernel> {
        BootCompleted::new(Board::answering(Ok(()), Ok(())), Kernel::answering(Ok(())))
    }

    fn attested<P: Port, K: KernelChecks>(
        witness: &BootCompleted<P, K>,
        id: EventId,
    ) -> Verdict<Step> {
        witness.observe(&record(id), Stream::Audit)
    }

    /// Every secondary of `P` online, then the boot's completion.
    fn boot_after_secondaries<P: Port, K: KernelChecks>(
        witness: &BootCompleted<P, K>,
    ) -> Verdict<Step> {
        for _ in 0..P::SECONDARIES {
            assert_eq!(attested(witness, ONLINE), Verdict::Pending);
        }
        attested(witness, COMPLETED)
    }

    // A one-CPU double would prove no secondary comes online.
    const _: () = assert!(Board::SECONDARIES >= 1);

    #[test]
    fn a_boot_cpu_alone_passes_as_its_boot_completes_once_the_kernel_checks_hold() {
        let witness = BootCompleted::new(BootCpuAlone, Kernel::answering(Ok(())));
        assert!(matches!(attested(&witness, COMPLETED), Verdict::Pass(_)));
        assert_eq!(witness.kernel.checks(), 1);
    }

    #[test]
    fn a_boot_with_every_secondary_online_passes_once_the_kernel_checks_hold() {
        assert!(matches!(boot_after_secondaries(&sound()), Verdict::Pass(_)));
    }

    #[test]
    fn a_failing_kernel_check_fails_the_run_at_its_own_step() {
        for step in [Step::HeapGrowth, Step::FaultHandler, Step::HeapArena] {
            let witness = BootCompleted::new(BootCpuAlone, Kernel::answering(Err(step)));
            assert_eq!(attested(&witness, COMPLETED), Verdict::Fail(step));
        }
    }

    #[test]
    fn the_port_is_checked_before_the_kernel() {
        let witness = BootCompleted::new(
            Board::answering(Err(Step::VideoInactive), Ok(())),
            Kernel::answering(Ok(())),
        );
        assert_eq!(
            attested(&witness, COMPLETED),
            Verdict::Fail(Step::VideoInactive)
        );
        assert_eq!(
            witness.kernel.checks(),
            0,
            "a board failing its own checks grows no heap"
        );
    }

    #[test]
    fn the_run_passes_on_whichever_lands_last_of_the_boot_and_its_secondaries() {
        let witness = sound();
        assert_eq!(
            attested(&witness, COMPLETED),
            Verdict::Pending,
            "no secondary online yet"
        );
        for _ in 1..Board::SECONDARIES {
            assert_eq!(attested(&witness, ONLINE), Verdict::Pending);
        }
        assert!(matches!(attested(&witness, ONLINE), Verdict::Pass(_)));

        assert!(matches!(boot_after_secondaries(&sound()), Verdict::Pass(_)));
    }

    #[test]
    fn a_secondary_that_will_not_start_or_fails_its_check_fails_the_run() {
        assert_eq!(
            attested(&sound(), START_FAILED),
            Verdict::Fail(Step::SecondaryStart)
        );
        let witness = BootCompleted::new(
            Board::answering(Ok(()), Err(Step::SecondaryHeld)),
            Kernel::answering(Ok(())),
        );
        assert_eq!(
            attested(&witness, ONLINE),
            Verdict::Fail(Step::SecondaryHeld)
        );
    }

    #[test]
    fn the_boot_is_checked_once() {
        let witness = sound();
        assert_eq!(attested(&witness, COMPLETED), Verdict::Pending);
        assert_eq!(attested(&witness, COMPLETED), Verdict::Pending);
        assert_eq!(witness.kernel.checks(), 1);
    }

    #[test]
    fn records_off_the_audit_stream_decide_nothing() {
        let witness = BootCompleted::new(BootCpuAlone, Kernel::answering(Ok(())));
        for id in [COMPLETED, ONLINE, START_FAILED] {
            assert_eq!(witness.observe(&record(id), Stream::Log), Verdict::Pending);
        }
        assert_eq!(witness.kernel.checks(), 0);
    }

    #[test]
    fn the_port_reads_the_diagnostic_stream_only_until_the_boot_completes() {
        let witness = sound();
        let note = record(EventId(1));
        assert_eq!(witness.observe(&note, Stream::Log), Verdict::Pending);
        assert_eq!(witness.observe(&note, Stream::Audit), Verdict::Pending);
        assert_eq!(
            witness.port.reads(),
            1,
            "an audit record is not the port's to read"
        );
        assert_eq!(attested(&witness, COMPLETED), Verdict::Pending);
        assert_eq!(witness.observe(&note, Stream::Log), Verdict::Pending);
        assert_eq!(
            witness.port.reads(),
            1,
            "a process may write the stream once the boot completes"
        );
    }
}
