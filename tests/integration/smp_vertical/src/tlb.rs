//! A cross-CPU TLB shootdown completes whatever interrupt state its initiator
//! and target are in, as the Arch HAL requires: from a target taking
//! interrupts, from a target spinning masked for a lock its initiator holds,
//! and between two masked initiators shooting at each other.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tairix_abi::PAGE_SIZE;
use tairix_arch_api::{CpuId, CpuMask, CrossCpuTlbShootdown};
use tairix_itest_port_kernel::{fail, note, pass, Interrupts};
use tairix_sync::irq::{InterruptControl, InterruptPark};
use tairix_sync::once::OnceCell;
use tairix_sync::IrqSafeSpinLock;

use crate::board::{arrive, idle, joined, start_with, Board, Port, MOST_CPUS};
use crate::Step;

/// A page every port's address space can name: a shootdown only ever
/// over-invalidates, so which page is immaterial.
pub(crate) const SHOOTDOWN_VADDR: u64 = 0x10_0000_0000;

const PAGE: u64 = PAGE_SIZE as u64;
const SECOND_PAGE: u64 = SHOOTDOWN_VADDR + PAGE;
const SPINNER_PAGE: u64 = SHOOTDOWN_VADDR + 2 * PAGE;
const BOOT_INITIATED_PAGE: u64 = SHOOTDOWN_VADDR + 3 * PAGE;
const SECONDARY_INITIATED_PAGE: u64 = SHOOTDOWN_VADDR + 4 * PAGE;
const USER_PAGE: u64 = SHOOTDOWN_VADDR + 5 * PAGE;

/// Past every port's single-page ceiling, so a targeted shootdown takes its
/// whole-TLB path.
const PAST_CEILING: usize = 64;

/// What the boot CPU tells the secondary to do next.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Command {
    /// Wait for the next command, taking interrupts.
    Wait = 0,
    /// Mask, then spin for the gate the boot CPU holds across a shootdown.
    SpinForGate = 1,
    /// Rendezvous masked with the boot CPU, then shoot down at it.
    ShootAtBoot = 2,
    /// Park for good.
    Stop = 3,
}

impl Command {
    fn read(word: &AtomicU32) -> Option<Self> {
        match word.load(Ordering::Acquire) {
            0 => Some(Self::Wait),
            1 => Some(Self::SpinForGate),
            2 => Some(Self::ShootAtBoot),
            3 => Some(Self::Stop),
            _ => None,
        }
    }
}

/// The boot CPU's and the secondary's handshake, and the handle the secondary
/// shoots through.
struct Handshake {
    command: AtomicU32,
    masked: AtomicBool,
    boot_masked: AtomicBool,
    done: AtomicBool,
    arch: OnceCell<&'static (dyn CrossCpuTlbShootdown + Sync)>,
}

fn handshake() -> &'static Handshake {
    static HANDSHAKE: Handshake = Handshake {
        command: AtomicU32::new(Command::Wait as u32),
        masked: AtomicBool::new(false),
        boot_masked: AtomicBool::new(false),
        done: AtomicBool::new(false),
        arch: OnceCell::new(),
    };
    &HANDSHAKE
}

/// The lock whose masked acquire spin must acknowledge a shootdown: the kernel
/// heap's discipline in miniature, one CPU holding it across a shootdown while
/// the other spins for it.
fn gate() -> &'static IrqSafeSpinLock<(), Interrupts> {
    static GATE: IrqSafeSpinLock<(), Interrupts> = IrqSafeSpinLock::new(());
    &GATE
}

/// What the shootdown run asks of a port beyond its CPUs.
pub(crate) trait Shootdown: Port {
    /// What the calling secondary must hold once it joined.
    fn secondary_holds() -> Result<(), Step> {
        Ok(())
    }

    /// What the boot CPU must hold, and the firmware must answer for
    /// `secondary`, once it joined.
    fn boot_holds(_secondary: CpuId) -> Result<(), Step> {
        Ok(())
    }
}

/// A secondary's run: join, then serve the boot CPU's commands taking
/// interrupts.
extern "C" fn secondary<P: Shootdown>(cpu: CpuId) -> ! {
    arrive::<P>(cpu);
    if let Err(step) = P::secondary_holds() {
        fail(step);
    }
    // SAFETY: joining installed the handler of every interrupt that can be
    // pending here.
    unsafe { Interrupts::unmask() };
    joined(cpu);
    serve()
}

/// Serve the boot CPU's commands. A cross-CPU store is the only wake source a
/// board with no scheduler and no timer has, so the wait spins, taking
/// interrupts: a shootdown landing meanwhile is acknowledged from its handler.
fn serve() -> ! {
    let handshake = handshake();
    loop {
        match Command::read(&handshake.command) {
            Some(Command::SpinForGate) => spin_for_gate(handshake),
            Some(Command::ShootAtBoot) => shoot_at_boot(handshake),
            // SAFETY: joining installed every handler that can be pending.
            Some(Command::Stop) => unsafe { idle() },
            Some(Command::Wait) | None => core::hint::spin_loop(),
        }
    }
}

/// Mask, then block on the gate the boot CPU holds: once the boot CPU sees
/// this CPU masked, the shootdown it raises can only be acknowledged from this
/// spin.
fn spin_for_gate(handshake: &Handshake) {
    let prior = Interrupts::disable();
    handshake.masked.store(true, Ordering::Release);
    drop(gate().lock());
    // SAFETY: `prior` is this CPU's own, from the `disable` above.
    unsafe { Interrupts::restore(prior) };
    finish(handshake);
}

/// Hold the gate, rendezvous masked, then shoot at the boot CPU. The held gate
/// gives the boot CPU, masked throughout, a spin to acknowledge from when this
/// CPU wins the mailbox.
fn shoot_at_boot(handshake: &Handshake) {
    let prior = Interrupts::disable();
    let held = gate().lock();
    handshake.masked.store(true, Ordering::Release);
    // Bare: neither CPU has touched the mailbox yet.
    await_flag(&handshake.boot_masked);
    match handshake.arch.get() {
        Ok(Some(arch)) => arch.shootdown_page(SECONDARY_INITIATED_PAGE),
        _ => fail(Step::Unpublished),
    }
    drop(held);
    // SAFETY: `prior` is this CPU's own, from the `disable` above.
    unsafe { Interrupts::restore(prior) };
    finish(handshake);
}

fn finish(handshake: &Handshake) {
    handshake
        .command
        .store(Command::Wait as u32, Ordering::Release);
    handshake.done.store(true, Ordering::Release);
}

/// Tell the secondary to run `command`.
fn ask(handshake: &Handshake, command: Command) {
    handshake.done.store(false, Ordering::Release);
    handshake.masked.store(false, Ordering::Release);
    handshake.command.store(command as u32, Ordering::Release);
}

/// Spin until `flag` is raised: a cross-CPU store is the only wake source.
fn await_flag(flag: &AtomicBool) {
    while !flag.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
}

/// Storage for a mask naming `cpu` alone.
fn only(cpu: CpuId) -> [AtomicU64; CpuMask::words_for(MOST_CPUS)] {
    let words = [const { AtomicU64::new(0) }; CpuMask::words_for(MOST_CPUS)];
    let (word, bit) = CpuMask::slot(cpu);
    if let Some(word) = words.get(word) {
        word.store(bit, Ordering::Relaxed);
    }
    words
}

/// Shootdowns at a target taking interrupts, each required to complete: the
/// second proves the mailbox is released for reuse, then targeted ones one
/// past every port's single-page ceiling, one too long to express, and one
/// whose mask names the initiator alone.
fn from_handler<A: CrossCpuTlbShootdown>(arch: &A, target: CpuId, boot: CpuId) {
    arch.shootdown_page(SHOOTDOWN_VADDR);
    arch.shootdown_page(SECOND_PAGE);
    let target_only = only(target);
    arch.shootdown_user_range(CpuMask::new(&target_only), USER_PAGE, 1);
    arch.shootdown_user_range(CpuMask::new(&target_only), SHOOTDOWN_VADDR, PAST_CEILING);
    arch.shootdown_user_range(CpuMask::new(&target_only), SHOOTDOWN_VADDR, usize::MAX);
    let boot_only = only(boot);
    arch.shootdown_user_range(CpuMask::new(&boot_only), SHOOTDOWN_VADDR, 1);
}

/// A shootdown at a target masked and spinning for the gate its initiator
/// holds across it: the target cannot take the interrupt, so only its spin can
/// acknowledge.
fn from_masked_spinner<A: CrossCpuTlbShootdown>(arch: &A, handshake: &Handshake) {
    {
        // Held before the secondary is told, so it cannot take the gate first
        // and leave the handler to acknowledge.
        let _held = gate().lock();
        ask(handshake, Command::SpinForGate);
        // Bare: no shootdown is in flight, so this wait owes the target nothing.
        await_flag(&handshake.masked);
        arch.shootdown_page(SPINNER_PAGE);
    }
    await_flag(&handshake.done);
}

/// Both CPUs masked before either takes the mailbox, then each shoots at the
/// other: whichever wins cannot finish until the loser acknowledges from its
/// own spin.
fn between_masked_initiators<A: CrossCpuTlbShootdown>(arch: &A, handshake: &Handshake) {
    ask(handshake, Command::ShootAtBoot);
    let prior = Interrupts::disable();
    handshake.boot_masked.store(true, Ordering::Release);
    // Bare: nothing is in flight until both CPUs are past this point.
    await_flag(&handshake.masked);
    arch.shootdown_page(BOOT_INITIATED_PAGE);
    // The secondary holds the gate across its own shootdown: when it won the
    // mailbox, this spin is where the boot CPU acknowledges.
    drop(gate().lock());
    // SAFETY: `prior` is this CPU's own, from the `disable` above.
    unsafe { Interrupts::restore(prior) };
    await_flag(&handshake.done);
}

/// Start every secondary of `board`, then shoot down at the first through each
/// way its acknowledge can come back.
pub(crate) fn run<P: Shootdown>(board: &Board<P::Arch>) -> ! {
    // One command word, so one secondary: with more, each would act on it.
    if board.cpus != tairix_test_board_wire::TLB_CPUS {
        fail(Step::Topology);
    }
    let handshake = handshake();
    if handshake.arch.set(board.arch).is_err() {
        fail(Step::Unpublished);
    }
    start_with::<P>(board, secondary::<P>);
    board.await_joined();
    let Some(target) = board.secondaries().next() else {
        fail(Step::Topology);
    };
    if let Err(step) = P::boot_holds(target) {
        fail(step);
    }
    note("every secondary joined");
    from_handler(board.arch, target, board.boot);
    note("a target taking interrupts acknowledged every shootdown");
    from_masked_spinner(board.arch, handshake);
    note("a target spinning masked for the initiator's lock acknowledged");
    between_masked_initiators(board.arch, handshake);
    handshake
        .command
        .store(Command::Stop as u32, Ordering::Release);
    pass("every shootdown completed, whatever interrupt state its initiator and target were in")
}
