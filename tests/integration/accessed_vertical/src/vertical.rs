//! The probe page and the run.

use tairix_arch_api::fatal::KernelFault;
use tairix_arch_api::mmu::{AccessTracking, AddressSpace, MapError, PageFlags};
use tairix_arch_api::tlb::TlbShootdown;
use tairix_itest_heap_frames::heap_frame;
use tairix_itest_port_kernel::{fail, pass, TEST_PAGE_VA};

/// An address of the space nothing maps.
const UNMAPPED_VA: u64 = 128 << 30;

/// What the probe frame holds, so each access reads real data.
const PROBE_BYTE: u8 = 0x5A;

tairix_itest_finisher::failure_table! {
    /// Why the referenced-bit vertical failed.
    pub enum Step {
        /// The fault slot was already claimed.
        FaultSlot = 1 => "the fault handler slot was already claimed",
        /// The port could not build or enter its address space.
        Space = 2 => "the address space could not be built",
        /// The probe page could not be allocated or mapped.
        Map = 3 => "the probe page could not be mapped",
        /// The port declared no referenced bit.
        Untracked = 4 => "the port declared no referenced bit",
        /// A misaligned address was not refused.
        Misaligned = 5 => "a misaligned address was not refused",
        /// An unmapped address was not refused.
        Unmapped = 6 => "an unmapped address was not reported unmapped",
        /// A fresh mapping read another bit than its port leaves.
        Fresh = 7 => "a fresh mapping read another bit than its port leaves",
        /// An access through the mapping read another byte.
        Data = 8 => "an access through the mapping read another byte",
        /// A page accessed since the last read read clear.
        Accessed = 9 => "an accessed page read cold",
        /// A page untouched since the last read read set.
        Cold = 10 => "an untouched page read accessed",
        /// A fault reached the unexpected-fault handler.
        Fault = 11 => "a fault the port did not resolve reached the handler",
    }
}

/// A port's translation, as the vertical probes it.
pub trait Port {
    /// The address space the probe page is mapped in.
    type Space: AddressSpace + TlbShootdown;

    /// What the referenced bit of a mapping nothing has touched reads: a port
    /// may set it as it maps, sparing the first access a fault.
    const FRESH_ACCESSED: bool;

    /// The address space, translating live, with the port's fault path armed
    /// to resolve a referenced-bit fault.
    ///
    /// # Errors
    ///
    /// [`Step::Space`] when it cannot be built.
    fn space() -> Result<Self::Space, Step>;
}

fn unexpected(_fault: KernelFault) -> ! {
    fail(Step::Fault)
}

/// Probe `P`'s referenced bit through every transition the clock scan relies
/// on.
pub fn run<P: Port>() -> ! {
    match probe::<P>() {
        Ok(()) => pass("the referenced bit tracked every access and every clear"),
        Err(step) => fail(step),
    }
}

fn probe<P: Port>() -> Result<(), Step> {
    tairix_arch_api::fault::set_fault_handler(unexpected).map_err(|_| Step::FaultSlot)?;
    let mut space = P::space()?;
    let (_, phys) = heap_frame::<0>();
    space
        .map_page(TEST_PAGE_VA, phys, PageFlags::READ | PageFlags::WRITE)
        .map_err(|_| Step::Map)?;
    TlbShootdown::publish_mappings(&mut space, TEST_PAGE_VA, 1);
    if !matches!(space.access_tracking(), AccessTracking::Supported) {
        return Err(Step::Untracked);
    }
    let mut referenced = |va| space.test_and_clear_accessed(va);
    expect(
        referenced(TEST_PAGE_VA + 0x123),
        Err(MapError::Misaligned),
        Step::Misaligned,
    )?;
    expect(
        referenced(UNMAPPED_VA),
        Err(MapError::NotMapped),
        Step::Unmapped,
    )?;
    expect(referenced(TEST_PAGE_VA), Ok(P::FRESH_ACCESSED), Step::Fresh)?;
    // SAFETY: `TEST_PAGE_VA` maps the probe frame read/write in the live space.
    unsafe { core::ptr::write_volatile(TEST_PAGE_VA as *mut u8, PROBE_BYTE) };
    for _ in 0..2 {
        if read_probe() != PROBE_BYTE {
            return Err(Step::Data);
        }
        expect(referenced(TEST_PAGE_VA), Ok(true), Step::Accessed)?;
        expect(referenced(TEST_PAGE_VA), Ok(false), Step::Cold)?;
    }
    Ok(())
}

/// Read the probe page through its mapping, which a port whose bit is
/// software-managed takes a fault for and resolves.
fn read_probe() -> u8 {
    // SAFETY: `TEST_PAGE_VA` maps the probe frame read/write in the live space.
    unsafe { core::ptr::read_volatile(TEST_PAGE_VA as *const u8) }
}

fn expect(
    got: Result<bool, MapError>,
    want: Result<bool, MapError>,
    step: Step,
) -> Result<(), Step> {
    if got == want {
        Ok(())
    } else {
        Err(step)
    }
}
