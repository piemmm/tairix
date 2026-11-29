//! The PL031 RTC and its line: discovered from the tree, bound in a table the
//! device-IRQ dispatcher fires, routed, armed, and read back.

use tairix_abi::IrqHandle;
use tairix_arch_aarch64::fdt::gic_device_intid;
use tairix_arch_aarch64::gic::{self, ActiveGic, GicController, MAX_INTID};
use tairix_arch_aarch64::{exceptions, paging};
use tairix_arch_api::BOOT_CPU;
use tairix_fdt::bus::{scan_translated, translated_reg};
use tairix_fdt::Fdt;
use tairix_kernel_irq::{IrqController, IrqTable, MaskError};
use tairix_kernel_sec::ProcessId;
use tairix_sync::once::OnceCell;

/// The PL031's current count.
const RTCDR: usize = 0x000;
/// The count at which the PL031 raises its interrupt.
const RTCMR: usize = 0x004;
/// Bit 0 unmasks the PL031's interrupt at the device.
const RTCIMSC: usize = 0x010;
/// Writing bit 0 clears the PL031's pending interrupt.
const RTCICR: usize = 0x01C;

/// The owner the line is bound to: no process runs here.
pub const OWNER: ProcessId = ProcessId(1);

tairix_itest_finisher::failure_table! {
    /// Why a device-IRQ vertical failed.
    pub enum Step {
        /// The tree could not be read.
        Tree = 2 => "the board's tree could not be read",
        /// The board gave no counter frequency.
        Clock = 3 => "the board gave no counter frequency",
        /// The GIC was not discovered or would not come up.
        Interrupts = 4 => "the GIC was not discovered or would not come up",
        /// The tree names no PL031.
        Rtc = 5 => "the tree names no PL031 real-time clock",
        /// The RTC's node names no SPI or register window this kernel can use.
        Line = 6 => "the RTC's node names no SPI or register window this kernel can use",
        /// The table refused to bind the line.
        Bind = 7 => "the IRQ table refused to bind the RTC's line",
        /// The dispatcher could not be installed.
        Dispatch = 8 => "the device-IRQ dispatcher could not be installed",
        /// The scheduler could not be built.
        Scheduler = 9 => "the scheduler could not be built",
        /// The waiter thread could not be spawned.
        Spawn = 10 => "the waiter thread could not be spawned",
        /// The waiter thread had not finished when the step budget ran out.
        Deadlock = 11 => "the waiter thread had not finished when the step budget ran out",
        /// The waiter finished without the line waking it.
        NotWoken = 12 => "the waiter finished without the line waking it",
        /// The line was not masked before the wake.
        Unmasked = 13 => "the line was not masked before the wake",
        /// The GIC refused the route.
        Route = 14 => "the GIC refused to route the line to the boot CPU",
        /// The wait ended other than ready.
        Wait = 15 => "the wait ended other than ready",
        /// The line could not be published to the dispatcher.
        Table = 16 => "the line could not be published to the dispatcher",
    }
}

impl From<tairix_itest_gic::Refusal> for Step {
    fn from(refusal: tairix_itest_gic::Refusal) -> Self {
        match refusal {
            tairix_itest_gic::Refusal::Tree => Self::Tree,
            tairix_itest_gic::Refusal::Clock => Self::Clock,
            tairix_itest_gic::Refusal::Gic => Self::Interrupts,
        }
    }
}

/// The line and the RTC behind it, as the dispatcher reaches them.
struct Line {
    table: &'static IrqTable,
    intid: u32,
    registers: usize,
}

impl Line {
    fn read(&self, register: usize) -> u32 {
        // SAFETY: a PL031 register inside the window the tree names, which the
        // port maps as device memory; a read has no side effect.
        unsafe { core::ptr::read_volatile(paging::mmio(self.registers + register) as *const u32) }
    }

    fn write(&self, register: usize, value: u32) {
        // SAFETY: as `read`; a write programs the RTC and touches no memory
        // Rust manages.
        unsafe {
            core::ptr::write_volatile(paging::mmio(self.registers + register) as *mut u32, value);
        }
    }
}

/// The line, for the dispatcher, which interrupt context reaches with no
/// environment.
fn published() -> &'static OnceCell<Line> {
    static LINE: OnceCell<Line> = OnceCell::new();
    &LINE
}

/// The GIC's mask as the table needs it: the orphan rule keeps this bridge out
/// of the arch crate, as it keeps production's
/// (`tairix_kernel::aarch64::gic_irq::GicIrqController`) in the kernel.
struct GicBridge(GicController<ActiveGic>);

impl IrqController for GicBridge {
    fn mask(&self, line: u32) -> Result<(), MaskError> {
        tairix_arch_api::IrqController::mask(&self.0, line).map_err(|_| MaskError::OutOfRange)
    }
}

fn bridge() -> &'static GicBridge {
    static BRIDGE: GicBridge = GicBridge(GicController::new(ActiveGic, MAX_INTID));
    &BRIDGE
}

/// The EL1 IRQ path's hand-off for a non-timer interrupt: clear the RTC at the
/// device, then fire the table, which masks the line before any waiter can see
/// the wake.
extern "C" fn dispatch(intid: u32) {
    let Ok(Some(line)) = published().get() else {
        return;
    };
    if intid == line.intid {
        line.write(RTCICR, 1);
        let _ = line.table.fire(intid, bridge());
    }
}

/// The RTC's SPI and register window, from its node.
fn discover(fdt: &Fdt<'_>) -> Result<(u32, usize), Step> {
    scan_translated(fdt, |node, levels, depth| {
        node.is_compatible("arm,pl031").then(|| {
            let intid = gic_device_intid(node).ok_or(Step::Line)?;
            let (base, len) = translated_reg(node, depth, levels, 0).ok_or(Step::Line)?;
            if len <= RTCICR as u64 {
                return Err(Step::Line);
            }
            usize::try_from(base)
                .map(|registers| (intid, registers))
                .map_err(|_| Step::Line)
        })
    })
    .unwrap_or(Err(Step::Rtc))
}

/// The PL031 RTC, its line bound in a table the device-IRQ dispatcher fires.
#[derive(Clone, Copy)]
pub struct Rtc {
    line: &'static Line,
    handle: IrqHandle,
}

impl Rtc {
    /// Find the RTC in `fdt`, bind its line in a table of its own, and install
    /// the dispatcher that fires it.
    ///
    /// # Errors
    ///
    /// The step that refused.
    pub fn bind(fdt: &Fdt<'_>) -> Result<Self, Step> {
        static TABLE: OnceCell<IrqTable> = OnceCell::new();

        let (intid, registers) = discover(fdt)?;
        TABLE.set(IrqTable::new(intid)).map_err(|_| Step::Table)?;
        let table = TABLE.get().ok().flatten().ok_or(Step::Table)?;
        let handle = table.bind(intid, OWNER).map_err(|_| Step::Bind)?.handle;
        published()
            .set(Line {
                table,
                intid,
                registers,
            })
            .map_err(|_| Step::Table)?;
        let line = published().get().ok().flatten().ok_or(Step::Table)?;
        exceptions::set_device_irq_dispatch(dispatch).map_err(|_| Step::Dispatch)?;
        Ok(Self { line, handle })
    }

    /// Route the line to the boot CPU, enable it, and arm the RTC to raise it
    /// about a second from now.
    ///
    /// # Errors
    ///
    /// [`Step::Route`] when the GIC refuses the route.
    ///
    /// # Safety
    ///
    /// The GIC is up and the dispatcher installed.
    pub unsafe fn arm(self) -> Result<(), Step> {
        // SAFETY: the caller vouches the GIC is up; these write only the RTC
        // line's route and enable.
        unsafe {
            gic::route_spi(self.line.intid, BOOT_CPU).map_err(|_| Step::Route)?;
            gic::enable_ppi(self.line.intid);
        }
        let next = self.line.read(RTCDR).wrapping_add(1);
        self.line.write(RTCMR, next);
        self.line.write(RTCIMSC, 1);
        Ok(())
    }

    /// The table the line is bound in.
    #[must_use]
    pub fn table(self) -> &'static IrqTable {
        self.line.table
    }

    /// The binding's handle.
    #[must_use]
    pub fn handle(self) -> IrqHandle {
        self.handle
    }

    /// Whether the line reads masked at the distributor, its enable bit
    /// read from the register rather than any cached state.
    #[must_use]
    pub fn masked(self) -> bool {
        let enabler = paging::mmio(gic::current().0 + gic::isenabler_offset(self.line.intid));
        // SAFETY: a distributor register in the window the tree named; a read
        // has no side effect.
        let word = unsafe { core::ptr::read_volatile(enabler as *const u32) };
        word & gic::isenabler_bit(self.line.intid) == 0
    }
}
