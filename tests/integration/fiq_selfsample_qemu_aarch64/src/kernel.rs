//! The run, shared by the GICv2 and GICv3 binaries.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use tairix_arch_aarch64::{userentry, watchdog};
use tairix_arch_api::{CpuId, FeatureSupport};
use tairix_itest_gic::Refusal;
use tairix_itest_port_kernel::{finish, interrupts_masked, note, Boot, Interrupts};
use tairix_sync::irq::InterruptControl;

use crate::tree::DTB_BLOB;

tairix_itest_port_kernel::serial_panic!();
tairix_itest_port_kernel::entry!(main);

/// The cadence: a tenth of the default quantum's ten milliseconds would do;
/// a hundredth of a second fires well inside the spin under TCG.
const CADENCE_DIVISOR: u64 = 100;

/// The window past the spin's entry its PC must land in: the spin is a tiny
/// leaf, so a page bounds it while refusing an unrelated PC.
const SPIN_WINDOW: u64 = 0x1000;

/// Spins before giving up, so a missing sample fails with a code rather than
/// on the runner's deadline.
const MAX_SPINS: u64 = 40_000_000_000;

/// `SPSR_EL1.I`: the interrupted context had IRQ taking masked.
const SPSR_I: u64 = 1 << 7;

/// `SPSR_EL1.F`: a context runs with FIQ masked.
const SPSR_F: u64 = 1 << 6;

tairix_itest_finisher::failure_table! {
    /// Why the FIQ self-sample vertical failed.
    pub enum Step {
        /// The tree could not be read.
        Tree = 2 => "the board's tree could not be read",
        /// The board gave no counter frequency.
        Clock = 3 => "the board gave no counter frequency",
        /// The GIC was not discovered or would not come up.
        Interrupts = 4 => "the GIC was not discovered or would not come up",
        /// The probe found Group 0 undeliverable as FIQ.
        Unsupported = 5 => "the probe found Group 0 undeliverable as FIQ to this kernel",
        /// No sample fired while the spin ran.
        NoSample = 6 => "no FIQ sample fired while the masked spin ran",
        /// The sampled context had IRQ taking unmasked.
        IrqTaken = 7 => "the sampled context did not have IRQ taking masked",
        /// The sample interrupted something other than the kernel.
        NotKernel = 8 => "the sample interrupted something other than the kernel",
        /// The sampled PC lies outside the spin.
        PcOutside = 9 => "the sampled PC lies outside the masked spin",
        /// The sample's backtrace was empty.
        NoBacktrace = 10 => "the sample's backtrace was empty",
        /// The backtrace's top is not the sampled PC.
        BacktraceMismatch = 11 => "the sample's backtrace does not start at the sampled PC",
        /// A supported probe left the cadence off FIQ.
        NotFiq = 12 => "a supported probe left the cadence off FIQ",
        /// User code would run with FIQ masked.
        El0FiqMasked = 13 => "the EL0 entry state masks FIQ on a board where the cadence is FIQ",
        /// IRQ taking was unmasked by the time the sample was read.
        Unmasked = 14 => "IRQ taking was unmasked by the time the sample was read",
    }
}

/// What the self-sample captured.
struct Sample {
    taken: AtomicBool,
    pc: AtomicU64,
    spsr: AtomicU64,
    top: AtomicU64,
    depth: AtomicUsize,
}

fn sample() -> &'static Sample {
    static SAMPLE: Sample = Sample {
        taken: AtomicBool::new(false),
        pc: AtomicU64::new(0),
        spsr: AtomicU64::new(0),
        top: AtomicU64::new(0),
        depth: AtomicUsize::new(0),
    };
    &SAMPLE
}

/// The cadence callback: a live snapshot of the interrupted context, as the
/// production watchdog dispatch reads it.
///
/// # Safety
///
/// `frame` is the live saved frame the FIQ dispatcher forwards.
unsafe extern "C" fn on_fiq(_cpu: CpuId, frame: *const u64) {
    let sample = sample();
    sample.pc.store(watchdog::read_elr_el1(), Ordering::Relaxed);
    sample
        .spsr
        .store(watchdog::read_spsr_el1(), Ordering::Relaxed);
    let mut trace = [0u64; 8];
    // SAFETY: `frame` is the live saved frame the FIQ dispatcher forwards, so
    // the walk runs over this CPU's own kernel stack.
    let depth = unsafe { watchdog::capture_sample_backtrace(frame, &mut trace) };
    sample
        .top
        .store(trace.first().copied().unwrap_or(0), Ordering::Relaxed);
    sample.depth.store(depth, Ordering::Relaxed);
    sample.taken.store(true, Ordering::Release);
}

/// Spin, issuing no yield and no syscall, until the sample fires: only an FIQ
/// can interrupt it. Out of line, so the sampled PC has a body to land in.
#[inline(never)]
extern "C" fn masked_spin() -> u64 {
    let mut spins = 0u64;
    while !sample().taken.load(Ordering::Acquire) {
        spins += 1;
        if spins >= MAX_SPINS {
            break;
        }
        core::hint::spin_loop();
    }
    spins
}

fn main(_boot: Boot) -> ! {
    finish(
        "a live FIQ sample named the DAIF.I-masked spin",
        self_sample(),
    )
}

fn self_sample() -> Result<(), Step> {
    let (fdt, counter_hz) = tairix_itest_gic::board(DTB_BLOB).map_err(refused)?;
    // SAFETY: once, on the boot CPU, before any interrupt source is armed.
    unsafe { tairix_itest_gic::bring_up_boot_cpu(&fdt) }.map_err(refused)?;
    // SAFETY: the boot CPU, the GIC and the vectors up, IRQ taking masked.
    let support = unsafe { watchdog::probe_fiq_deliverability(counter_hz) };
    if !matches!(support, FeatureSupport::Supported) {
        return Err(Step::Unsupported);
    }
    note("Group 0 reaches this kernel as FIQ");
    // With FIQ masked at EL0, a CPU-bound user task could never be sampled.
    if !watchdog::fiq_cadence_enabled() {
        return Err(Step::NotFiq);
    }
    if userentry::el0_spsr(watchdog::fiq_cadence_enabled()) & SPSR_F != 0 {
        return Err(Step::El0FiqMasked);
    }
    watchdog::set_watchdog_callback(on_fiq);
    // SAFETY: the GIC and the vectors are up, the callback is installed, and
    // the probe enabled Group 0 as FIQ on this CPU.
    unsafe { watchdog::init_local_watchdog((counter_hz / CADENCE_DIVISOR).max(1)) };
    // A production critical section: IRQ masked, FIQ left clear where the
    // probe found it deliverable. Never restored; the run ends here.
    let _section = Interrupts::disable();
    let spin_entry = masked_spin as extern "C" fn() -> u64 as usize as u64;
    let _ = masked_spin();

    let sample = sample();
    if !sample.taken.load(Ordering::Acquire) {
        return Err(Step::NoSample);
    }
    if !interrupts_masked() {
        return Err(Step::Unmasked);
    }
    let pc = sample.pc.load(Ordering::Relaxed);
    let spsr = sample.spsr.load(Ordering::Relaxed);
    if spsr & SPSR_I == 0 {
        Err(Step::IrqTaken)
    } else if !watchdog::spsr_in_kernel(spsr) {
        Err(Step::NotKernel)
    } else if pc < spin_entry || pc >= spin_entry.saturating_add(SPIN_WINDOW) {
        Err(Step::PcOutside)
    } else if sample.depth.load(Ordering::Relaxed) == 0 {
        Err(Step::NoBacktrace)
    } else if sample.top.load(Ordering::Relaxed) != pc {
        Err(Step::BacktraceMismatch)
    } else {
        Ok(())
    }
}

fn refused(refusal: Refusal) -> Step {
    match refusal {
        Refusal::Tree => Step::Tree,
        Refusal::Clock => Step::Clock,
        Refusal::Gic => Step::Interrupts,
    }
}
