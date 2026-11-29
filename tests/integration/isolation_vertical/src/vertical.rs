//! The two roots, the fault and the run.

use core::sync::atomic::{AtomicPtr, Ordering};

use tairix_arch_api::fatal::KernelFault;
use tairix_arch_api::mmu::{AddressSpace, PageFlags};
use tairix_itest_heap_frames::heap_frame;
use tairix_itest_port_kernel::{fail, pass, TEST_PAGE_VA};

/// What the victim's frame holds throughout.
const VICTIM_BYTE: u8 = 0x5A;

/// The victim's frame once the attacker's root is live, and null before:
/// a fault handler is handed no context.
static ATTACKED: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());

tairix_itest_finisher::failure_table! {
    /// Why the memory-isolation vertical failed.
    pub enum Step {
        /// The fault slot was already claimed.
        FaultSlot = 1 => "the fault handler slot was already claimed",
        /// A process root could not be built.
        Root = 2 => "a process root could not be built",
        /// The victim's page could not be mapped.
        Map = 3 => "the victim's page could not be mapped",
        /// The victim's root did not read its own page.
        VictimUnread = 4 => "the victim's root did not read its own page",
        /// A fault came before the attacker's root was live.
        EarlyFault = 5 => "a fault came before the attacker's root was live",
        /// The attacker's read raised another fault than an unmapped read's.
        WrongFault = 6 => "the attacker's read raised another fault",
        /// The fault named another address than the victim's page.
        WrongAddress = 7 => "the fault named another address than the victim's page",
        /// The victim's frame no longer held its byte.
        Corrupted = 8 => "the victim's frame was changed",
        /// The attacker's root read the victim's page.
        NoFault = 9 => "the attacker's root read the victim's page",
    }
}

/// A port's translation, as the vertical sets two roots against each other.
pub trait Port {
    /// A process root.
    type Space: AddressSpace;

    /// An empty process root, the kernel still reachable under it.
    fn root() -> Option<Self::Space>;

    /// Arm the port's fault path so a translation fault reaches the handler.
    fn arm_faults();

    /// Whether `fault` is the fault a supervisor read of an unmapped page
    /// raises.
    fn unmapped_read(fault: &KernelFault) -> bool;
}

fn on_fault<P: Port>(fault: KernelFault) -> ! {
    let victim = ATTACKED.load(Ordering::Acquire);
    if victim.is_null() {
        fail(Step::EarlyFault);
    }
    if !P::unmapped_read(&fault) {
        fail(Step::WrongFault);
    }
    if fault.address != Some(TEST_PAGE_VA) {
        fail(Step::WrongAddress);
    }
    // SAFETY: the victim's frame is leaked kernel memory, which every root
    // keeps reachable.
    if unsafe { victim.read_volatile() } != VICTIM_BYTE {
        fail(Step::Corrupted);
    }
    pass("the attacker's root faulted on the victim's page, which stayed intact")
}

/// Map a page into a victim's root alone, read it there, then read the same
/// address under an attacker's root, which must fault.
pub fn run<P: Port>() -> ! {
    match attack::<P>() {
        Ok(()) => fail(Step::NoFault),
        Err(step) => fail(step),
    }
}

/// Answers only if the attacker's read returned.
fn attack<P: Port>() -> Result<(), Step> {
    tairix_arch_api::fault::set_fault_handler(on_fault::<P>).map_err(|_| Step::FaultSlot)?;
    let (frame, phys) = heap_frame::<VICTIM_BYTE>();
    let mut victim = P::root().ok_or(Step::Root)?;
    victim
        .map_page(TEST_PAGE_VA, phys, PageFlags::READ | PageFlags::WRITE)
        .map_err(|_| Step::Map)?;
    let attacker = P::root().ok_or(Step::Root)?;
    P::arm_faults();
    // SAFETY: every root the port builds keeps the kernel's code, stack and
    // heap mapped.
    unsafe { victim.activate() };
    if read_victim_va() != VICTIM_BYTE {
        return Err(Step::VictimUnread);
    }
    ATTACKED.store(frame.0.as_mut_ptr(), Ordering::Release);
    // SAFETY: as for the victim's root.
    unsafe { attacker.activate() };
    let _ = read_victim_va();
    Ok(())
}

fn read_victim_va() -> u8 {
    // SAFETY: a read of one byte, mapped under the victim's root; under the
    // attacker's it faults, and the handler never returns.
    unsafe { core::ptr::read_volatile(TEST_PAGE_VA as *const u8) }
}
