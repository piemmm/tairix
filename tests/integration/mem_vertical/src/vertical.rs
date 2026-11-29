//! The two verticals' programs, audit, watch and runs.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tairix_abi::{SyscallNumber, FAULT_EXIT_STATUS, PAGE_SIZE};
use tairix_digits::decimal::{significant, spelled};
use tairix_itest_user_chassis::{
    exited_with, Audit, Call, Failure, Machine, Program, Vertical, Watch,
};
use tairix_itest_witness::field_str;
use tairix_kernel::spawn_layout::{CHILD_USER_BIAS, MMIO_WINDOW_OFFSET};
use tairix_kernel_core::{forever, AuditEvent, DispatchOutcome};
use tairix_log::Event;
use tairix_test_mem_wire::{PROGRAM, REGION_PAGES};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// Where the program's `FIXED` map goes: just below the device window, a
/// guard page clear of it, in the gap every spawn's layout leaves above its
/// image, stack and startup block.
const FIXED_VA: u64 =
    CHILD_USER_BIAS + MMIO_WINDOW_OFFSET - ((REGION_PAGES + 1) * PAGE_SIZE) as u64;
static FIXED_VA_ARG: [u8; significant(FIXED_VA)] = spelled(FIXED_VA);

const MEM_MAP: Program = Program {
    path: "/bin/mem-map",
    rxe: MEM_MAP_RXE,
    caps: &[],
    args: &[PROGRAM, &FIXED_VA_ARG],
};

const HEAP: Program = Program {
    path: "/bin/heap",
    rxe: HEAP_RXE,
    caps: &[],
    args: &[b"heap"],
};

/// The program's `FIXED` region over its life: placed at [`FIXED_VA`], given
/// back, and read after, the fault that kills the program. The kill counts
/// only once both calls succeeded: a fault before the use after release
/// proves nothing.
struct FixedRegion {
    placed: AtomicBool,
    released: AtomicBool,
    kills: AtomicU32,
    after_release: AtomicU32,
}

impl FixedRegion {
    /// The vertical's one region, its watch and its audit alike.
    fn shared() -> &'static Self {
        static REGION: FixedRegion = FixedRegion {
            placed: AtomicBool::new(false),
            released: AtomicBool::new(false),
            kills: AtomicU32::new(0),
            after_release: AtomicU32::new(0),
        };
        &REGION
    }
}

impl Watch for FixedRegion {
    fn after(&self, call: &Call, outcome: &DispatchOutcome) {
        let returned =
            |value: u64| matches!(outcome, DispatchOutcome::Returned(Ok(got)) if *got == value);
        let [first, _, third, ..] = call.args.0;
        match SyscallNumber::from_register(call.number) {
            Ok(SyscallNumber::MEM_MAP) if third == FIXED_VA && returned(FIXED_VA) => {
                self.placed.store(true, Ordering::Release);
            }
            Ok(SyscallNumber::MEM_UNMAP)
                if first == FIXED_VA && returned(0) && self.placed.load(Ordering::Acquire) =>
            {
                self.released.store(true, Ordering::Release);
            }
            _ => {}
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        if self.released.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err("the FIXED region was not placed and given back")
        }
    }
}

impl Audit for FixedRegion {
    fn observe(&self, event: &Event<'_>) {
        if event.id != AuditEvent::TaskFaultKilled.id() {
            return;
        }
        self.kills.fetch_add(1, Ordering::Relaxed);
        if self.released.load(Ordering::Acquire)
            && field_str(event, "access") == Some("read")
            && field_str(event, "fault_class") == Some("wild")
        {
            self.after_release.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        match (
            self.kills.load(Ordering::Relaxed),
            self.after_release.load(Ordering::Relaxed),
        ) {
            (1, 1) => Ok(()),
            (1, _) => {
                Err("the program was killed by a fault other than its read of the released region")
            }
            _ => Err("expected exactly one fault kill"),
        }
    }
}

/// Anonymous memory, placed and `FIXED`, and the fault its release leaves.
pub struct MemMap;

impl Vertical for MemMap {
    const NAME: &'static str = "mem-map";

    fn audit() -> Option<&'static dyn Audit> {
        Some(FixedRegion::shared())
    }

    fn watch() -> Option<&'static dyn Watch> {
        Some(FixedRegion::shared())
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        exited_with(machine.reap(machine.spawn(&MEM_MAP)?)?, FAULT_EXIT_STATUS)
    }
}

/// The ranges the heap gave back, and the releases it was refused: a refusal
/// is an arena that silently stops shrinking, which the program's own values
/// cannot see.
struct HeapReleases {
    released: AtomicU64,
    refused: AtomicU64,
}

impl Watch for HeapReleases {
    fn after(&self, call: &Call, outcome: &DispatchOutcome) {
        if SyscallNumber::from_register(call.number) != Ok(SyscallNumber::MEM_UNMAP) {
            return;
        }
        if let DispatchOutcome::Returned(result) = outcome {
            let tally = if result.is_ok() {
                &self.released
            } else {
                &self.refused
            };
            tally.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        if self.refused.load(Ordering::Relaxed) != 0 {
            Err("the kernel refused a release the heap asked for")
        } else if self.released.load(Ordering::Relaxed) == 0 {
            Err("the heap gave no range back")
        } else {
            Ok(())
        }
    }
}

/// The runtime's heap over `mem_map`.
pub struct Heap;

impl Vertical for Heap {
    const NAME: &'static str = "heap";

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(HeapReleases {
            released: AtomicU64::new(0),
            refused: AtomicU64::new(0),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&HEAP)
    }
}
