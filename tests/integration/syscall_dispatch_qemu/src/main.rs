//! Stage 2.7 follow-up (f6) QEMU integration test: a `Dispatcher` synthesised
//! after the production boot answers an unaudited `cap_query` and audits one
//! `exit`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    extern crate alloc;

    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use tairix_abi::{CapabilityId, Errno, SyscallNumber};
    use tairix_arch_x86_64::apic_timer::Calibration;
    use tairix_arch_x86_64::kernel_arch::{X86_64Arch, X86_64ArchStorage};
    use tairix_caps::CapabilitySet;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_witness::SYSCALL_INVOKED;
    use tairix_kernel::{BinArch, SerialSink};
    use tairix_kernel_core::{
        forever, AddressSpaceRegistry, AuditEvent, BootReserve, IrqRouting, KernelSyscallHandlers,
        RandomReserve,
    };
    use tairix_kernel_ipc::PortRegistry;
    use tairix_kernel_irq::{IrqTable, UnsupportedController};
    use tairix_kernel_sched_eevdf::{Priority, Scheduler, SchedulerConfig, TaskAction};
    use tairix_kernel_sec::{CapTable, ProcessId, TaskCapabilities, TaskId as SecTaskId, UserId};
    use tairix_kernel_syscall::{CallerContext, Dispatcher, RawArgs};
    use tairix_log::{Event, Sink};
    use tairix_sync::RwLock;

    tairix_itest_finisher::failure_table! {
        /// Where the synthesised dispatch failed.
        pub enum Step {
            /// The arch handle was refused.
            Arch = 1 => "the synthesised arch handle could not be built",
            /// The scheduler was refused.
            Scheduler = 2 => "the synthesised scheduler could not be built",
            /// The calling task was not spawned.
            Spawn = 3 => "the calling task could not be spawned",
            /// The caller's capabilities were not derived.
            CallerCaps = 4 => "the calling task's capabilities could not be derived",
            /// The table record was not derived.
            TableRecord = 5 => "the capability-table record could not be derived",
            /// The table refused the record.
            CapTable = 6 => "the capability table refused the calling task's record",
            /// `cap_query` answered wrongly.
            CapQuery = 7 => "cap_query for CAP_TIME_SET did not answer 1",
            /// `cap_query` was audited.
            CapQueryAudited = 8 => "the unaudited cap_query emitted a syscall record",
            /// An aliased number was not refused.
            AliasedNumber = 9 => "a syscall number above the identifier space was not refused",
            /// `exit` was refused.
            Exit = 10 => "the exit syscall was refused",
            /// `exit` was not audited exactly once.
            ExitAudit = 11 => "exit did not emit exactly one syscall record",
        }
    }

    /// The quartet's audit sink: its records reach no boot sink, so it writes them to serial.
    struct InnerAuditSink {
        /// Dispatched-syscall records seen.
        invoked: AtomicU32,
    }

    impl InnerAuditSink {
        /// None seen.
        const fn new() -> Self {
            Self {
                invoked: AtomicU32::new(0),
            }
        }

        /// Dispatched-syscall records seen so far.
        fn invoked(&self) -> u32 {
            self.invoked.load(Ordering::Acquire)
        }
    }

    impl Sink for InnerAuditSink {
        fn write_event(&self, event: &Event<'_>) {
            SerialSink::new().write_event(event);
            if event.id == SYSCALL_INVOKED {
                self.invoked.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Build the quartet apart from the production `KernelState` and drive `cap_query`, `exit`.
    fn run_synthesised_test(audit: &InnerAuditSink) -> Result<(), Step> {
        let storage: &'static X86_64ArchStorage<1> = forever(Box::new(X86_64ArchStorage::new()));
        let cpu_to_lapic: [Option<u32>; 1] = [Some(0)];
        let arch_inner = X86_64Arch::new(storage, 0, 0, &cpu_to_lapic).map_err(|_| Step::Arch)?;
        // Neither dispatched syscall reads the clock or touches an interrupt controller.
        let calibration = Calibration {
            ticks_per_second: 100_000,
            initial_count: 100,
            period_micros: 1_000,
            tsc_per_second: 1_000_000_000,
        };
        let arch = Arc::new(BinArch::new(
            arch_inner,
            calibration,
            IrqRouting::unsupported(),
        ));

        let sched = Scheduler::new(SchedulerConfig::defaults_for(1), arch.clone())
            .map_err(|_| Step::Scheduler)?;
        // Never run: it gives `exit` a real task to remove.
        let task_id = sched
            .spawn(0, Priority::Normal, |_| TaskAction::Exit)
            .map_err(|_| Step::Spawn)?;

        let mut grant = CapabilitySet::empty();
        grant.insert(CapabilityId::TIME_SET);
        let task_caps =
            TaskCapabilities::derive(ProcessId(task_id), UserId(1000), grant, grant, audit)
                .map_err(|_| Step::CallerCaps)?;
        let cap_table = RwLock::new(CapTable::new());
        // `exit` evicts the caller's capability record before its task.
        let table_record =
            TaskCapabilities::derive(ProcessId(task_id), UserId(1000), grant, grant, audit)
                .map_err(|_| Step::TableRecord)?;
        if cap_table.write().insert(table_record).is_err() {
            return Err(Step::CapTable);
        }

        let irq_table = IrqTable::new(0);
        let irq_controller = UnsupportedController;
        let port_registry = RwLock::new(PortRegistry::new());
        let aspace_registry = RwLock::new(AddressSpaceRegistry::new());
        let rng: RwLock<Box<dyn RandomReserve + Send + Sync>> =
            RwLock::new(Box::new(BootReserve::new()) as Box<dyn RandomReserve + Send + Sync>);
        let handlers: KernelSyscallHandlers<'_, BinArch> = KernelSyscallHandlers::new(
            &sched,
            &cap_table,
            &*arch,
            audit,
            &irq_table,
            &irq_controller,
            &port_registry,
            &aspace_registry,
            &rng,
        );
        let dispatcher = Dispatcher::new(&handlers, audit);
        let caller = CallerContext {
            task_id: SecTaskId(task_id),
            caps: &task_caps,
        };

        // `cap_query` is unaudited, so its answer is the evidence.
        let cap_query = u64::from(SyscallNumber::CAP_QUERY.as_u16());
        let mut args = RawArgs::ZERO;
        args.0[0] = u64::from(CapabilityId::TIME_SET.as_u16());
        if dispatcher.dispatch(&caller, cap_query, args) != Ok(1) {
            return Err(Step::CapQuery);
        }
        if audit.invoked() != 0 {
            return Err(Step::CapQueryAudited);
        }

        let exit = u64::from(SyscallNumber::EXIT.as_u16());
        let exit_args = RawArgs::ZERO;
        // A bit above the identifier space names no syscall: a dispatcher that narrowed the
        // register would run `exit` here.
        let aliased = (1u64 << 16) | exit;
        if dispatcher.dispatch(&caller, aliased, exit_args) != Err(Errno::OutOfRange) {
            return Err(Step::AliasedNumber);
        }
        if dispatcher.dispatch(&caller, exit, exit_args).is_err() {
            return Err(Step::Exit);
        }
        // Exactly one: no duplicate, and the record was delivered.
        if audit.invoked() != 1 {
            return Err(Step::ExitAudit);
        }
        Ok(())
    }

    /// Drives the synthesised dispatch once the boot completes.
    struct SynthesisedDispatch {
        /// The dispatch has been driven.
        driven: AtomicBool,
        /// The quartet's audit sink.
        inner: InnerAuditSink,
    }

    impl SynthesisedDispatch {
        /// Not yet driven.
        const fn new() -> Self {
            Self {
                driven: AtomicBool::new(false),
                inner: InnerAuditSink::new(),
            }
        }
    }

    impl Witness for SynthesisedDispatch {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Audit
                || event.id != AuditEvent::BootCompleted.id()
                || self.driven.swap(true, Ordering::AcqRel)
            {
                return Verdict::Pending;
            }
            match run_synthesised_test(&self.inner) {
                Ok(()) => Verdict::Pass("cap_query answered unaudited and exit was audited once"),
                Err(step) => Verdict::Fail(step),
            }
        }
    }

    // `SyscallInvoked` is `Debug`, below the default filter, and the inner sink counts it.
    tairix_itest_boot_chassis::observed_kernel!(SynthesisedDispatch, Level::Debug);
}

#[cfg(not(itest_x86_64))]
fn main() {}
