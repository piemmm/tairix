//! BCM2711 power-management block (Raspberry Pi 4): the V3D's reset and the
//! two AXI bridges carrying its traffic, as the Arch HAL [`DeviceReset`]
//! slice.
//!
//! The kernel holds them because the reset turns off the MMU inside the V3D
//! (`plans/GPU.md` GP9.4); the binary reaches this only through
//! `crate::devreset`. The sequencing is host-tested through the [`PmMmio`]
//! seam. The register facts — `PM_GRAFX`'s V3D reset bit, the password
//! every write carries, each bridge's stop request and its acknowledgement —
//! are read from the GPL-2.0+ `bcm2835-power` driver, verified on the Pi with
//! GP9.6. A bridge acknowledges only with the V3D's clock running, so a
//! release waits to see its register bridge acknowledge before touching
//! anything behind it.

use tairix_abi::{HwNode, HwResourceKind};
use tairix_arch_api::{DeviceReset, ResetError, ResetLine};
use tairix_fdt::{scan_translated, translated_reg, BusLevel, Node};
use tairix_sync::SpinLock;

use crate::fdt::Fdt;
use crate::platform::PM_COMPATIBLE;

/// The V3D's reset and power domain as the block's binding numbers them
/// (`include/dt-bindings/soc/bcm2835-pm.h`, GPL-2.0+ OR MIT).
const V3D_RESET: u32 = 0;
const V3D_POWER_DOMAIN: u32 = 1;

/// The one line this block's driver hands out.
const V3D_LINE: ResetLine = ResetLine::new(0);

const PM_GRAFX: usize = 0x10c;
/// Active low: clear holds the V3D in reset.
const PM_V3DRSTN: u32 = 1 << 6;
/// Every write to the block carries it in its top byte.
const PM_PASSWORD: u32 = 0x5a00_0000;
const PASSWORD_MASK: u32 = 0xff00_0000;

/// The bridge carrying the CPU's accesses to the V3D's registers.
const ASB_V3D_REGISTERS: usize = 0x08;
/// The bridge carrying the V3D's accesses to memory.
const ASB_V3D_MEMORY: usize = 0x0c;
const ASB_REQ_STOP: u32 = 1 << 0;
const ASB_ACK: u32 = 1 << 1;

/// The windows the block's `reg-names` name.
const PM_WINDOW: &[u8] = b"pm";
const BRIDGE_WINDOW: &[u8] = b"rpivid_asb";
const PM_WINDOW_LEN: u64 = PM_GRAFX as u64 + 4;
const BRIDGE_WINDOW_LEN: u64 = ASB_V3D_MEMORY as u64 + 4;
/// Each register is a 32-bit word, read and written whole.
const REGISTER_ALIGN: u64 = core::mem::align_of::<u32>() as u64;

/// How long a bridge has to acknowledge, a hundredfold the microsecond the
/// `bcm2835-power` driver allows; one whose clock is stopped never does.
const ACK_BOUND_NS: u64 = 100_000;
/// How long the reset is held for it to propagate: 32 cycles of the V3D's
/// slowest clock.
const PROPAGATE_NS: u64 = 1_000;

/// Register access to the block's two windows, and the time its bounded
/// waits are measured in.
pub trait PmMmio {
    /// A 32-bit read of the power-management window.
    fn pm_read(&self, offset: usize) -> u32;
    /// A 32-bit write to the power-management window.
    fn pm_write(&self, offset: usize, value: u32);
    /// A 32-bit read of the V3D's bridge window.
    fn bridge_read(&self, offset: usize) -> u32;
    /// A 32-bit write to the V3D's bridge window.
    fn bridge_write(&self, offset: usize, value: u32);
    /// Monotonic nanoseconds.
    fn now_ns(&self) -> u64;
}

/// The block's V3D reset over a [`PmMmio`] backend.
pub struct Bcm2711Pm<M: PmMmio> {
    mmio: M,
    /// The block's power-management window, by which its node is known.
    pm_base: u64,
    /// One operation at a time: each is a read-modify-write sequence.
    serial: SpinLock<()>,
}

impl<M: PmMmio> Bcm2711Pm<M> {
    /// The block whose power-management window is at `pm_base`, behind
    /// `mmio`. Its identity register lies past the bridge window its tree
    /// gives, so the block is known by its tree alone.
    pub const fn new(mmio: M, pm_base: u64) -> Self {
        Self {
            mmio,
            pm_base,
            serial: SpinLock::new(()),
        }
    }

    fn is_block(&self, node: &HwNode) -> bool {
        node.resources()
            .iter()
            .find(|resource| resource.kind() == Some(HwResourceKind::Mmio))
            .is_some_and(|window| window.base() == self.pm_base)
    }

    fn wait_until(&self, done: impl Fn(&Self) -> bool, bound_ns: u64) -> bool {
        let deadline = self.mmio.now_ns().saturating_add(bound_ns);
        loop {
            if done(self) {
                return true;
            }
            if self.mmio.now_ns() >= deadline {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    fn acknowledged(&self, bridge: usize) -> bool {
        self.mmio.bridge_read(bridge) & ASB_ACK != 0
    }

    fn request_stop(&self, bridge: usize, stop: bool) {
        let kept = self.mmio.bridge_read(bridge) & !(PASSWORD_MASK | ASB_REQ_STOP);
        let request = if stop { ASB_REQ_STOP } else { 0 };
        self.mmio.bridge_write(bridge, PM_PASSWORD | kept | request);
    }

    /// Stop `bridge`, answering whether it acknowledged in time.
    fn stop(&self, bridge: usize) -> bool {
        self.request_stop(bridge, true);
        self.wait_until(|pm| pm.acknowledged(bridge), ACK_BOUND_NS)
    }

    /// Restart a stopped `bridge`, answering whether it acknowledged both
    /// the stop and the restart: only a clocked bridge answers either.
    fn restart(&self, bridge: usize) -> bool {
        if !self.stop(bridge) {
            return false;
        }
        self.request_stop(bridge, false);
        self.wait_until(|pm| !pm.acknowledged(bridge), ACK_BOUND_NS)
    }

    fn set_reset(&self, held: bool) {
        let kept = self.mmio.pm_read(PM_GRAFX) & !(PASSWORD_MASK | PM_V3DRSTN);
        let released = if held { 0 } else { PM_V3DRSTN };
        self.mmio.pm_write(PM_GRAFX, PM_PASSWORD | kept | released);
    }

    fn hold_serialised(&self) {
        // Stopping a bridge whose clock is stopped is not acknowledged, but
        // nothing crosses it then; the reset holds the device regardless.
        self.stop(ASB_V3D_REGISTERS);
        self.stop(ASB_V3D_MEMORY);
        self.set_reset(true);
        let start = self.mmio.now_ns();
        self.wait_until(
            |pm| pm.mmio.now_ns().saturating_sub(start) >= PROPAGATE_NS,
            PROPAGATE_NS.saturating_mul(2),
        );
    }
}

impl<M: PmMmio + Sync> DeviceReset for Bcm2711Pm<M> {
    fn line(
        &self,
        provider: &HwNode,
        reset: u32,
        power: Option<(&HwNode, u32)>,
    ) -> Option<ResetLine> {
        let powered_here =
            power.is_none_or(|(domain, index)| self.is_block(domain) && index == V3D_POWER_DOMAIN);
        (self.is_block(provider) && reset == V3D_RESET && powered_here).then_some(V3D_LINE)
    }

    fn hold(&self, line: ResetLine) {
        if line == V3D_LINE {
            let _serial = self.serial.lock();
            self.hold_serialised();
        }
    }

    fn release(&self, line: ResetLine) -> Result<(), ResetError> {
        if line != V3D_LINE {
            return Err(ResetError::NoAnswer);
        }
        let _serial = self.serial.lock();
        self.set_reset(false);
        if self.restart(ASB_V3D_REGISTERS) {
            Ok(())
        } else {
            self.hold_serialised();
            Err(ResetError::NoAnswer)
        }
    }

    fn open(&self, line: ResetLine) -> Result<(), ResetError> {
        if line != V3D_LINE {
            return Err(ResetError::NoAnswer);
        }
        let _serial = self.serial.lock();
        if self.restart(ASB_V3D_MEMORY) {
            Ok(())
        } else if self.stop(ASB_V3D_MEMORY) {
            Err(ResetError::NoAnswer)
        } else {
            Err(ResetError::Undrained)
        }
    }

    fn drain(&self, line: ResetLine) -> Result<(), ResetError> {
        if line != V3D_LINE {
            return Err(ResetError::Undrained);
        }
        let _serial = self.serial.lock();
        if self.stop(ASB_V3D_MEMORY) {
            Ok(())
        } else {
            Err(ResetError::Undrained)
        }
    }
}

/// The block's two windows, CPU-physical.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PmWindows {
    /// The power-management registers.
    pub pm: u64,
    /// The V3D's bridge registers.
    pub bridges: u64,
}

fn window(
    node: &Node<'_>,
    depth: usize,
    levels: &[BusLevel<'_>],
    name: &[u8],
    len: u64,
) -> Option<u64> {
    let index = node
        .property("reg-names")?
        .iter_strings()
        .position(|named| named == name)?;
    let (base, length) = translated_reg(node, depth, levels, index)?;
    (length >= len && base.is_multiple_of(REGISTER_ALIGN)).then_some(base)
}

/// The windows of the block `fdt` describes, or [`None`] for a tree with no
/// such block or one whose windows are absent, too short, or off a register's
/// alignment.
#[must_use]
pub fn pm_windows(fdt: &Fdt<'_>) -> Option<PmWindows> {
    scan_translated(fdt, |node, levels, depth| {
        if !node.is_compatible(PM_COMPATIBLE) {
            return None;
        }
        Some(PmWindows {
            pm: window(node, depth, levels, PM_WINDOW, PM_WINDOW_LEN)?,
            bridges: window(node, depth, levels, BRIDGE_WINDOW, BRIDGE_WINDOW_LEN)?,
        })
    })
}

/// Bare-metal [`PmMmio`] over the discovered windows, reached through the
/// direct map's register view.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub struct VolatilePmMmio {
    pm: usize,
    bridges: usize,
    counter: tairix_arch_api::CounterRate,
}

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
impl PmMmio for VolatilePmMmio {
    fn pm_read(&self, offset: usize) -> u32 {
        // SAFETY: `offset` is one of this module's word offsets, within the
        // `PM_WINDOW_LEN` bytes from the word-aligned base `pm_windows`
        // found, which `configure_from_fdt` checked the direct map types as
        // registers at the same alignment.
        unsafe { core::ptr::read_volatile((self.pm + offset) as *const u32) }
    }
    fn pm_write(&self, offset: usize, value: u32) {
        // SAFETY: as `pm_read`, a 32-bit store.
        unsafe { core::ptr::write_volatile((self.pm + offset) as *mut u32, value) }
    }
    fn bridge_read(&self, offset: usize) -> u32 {
        // SAFETY: as `pm_read`, within `BRIDGE_WINDOW_LEN` of the bridge
        // window.
        unsafe { core::ptr::read_volatile((self.bridges + offset) as *const u32) }
    }
    fn bridge_write(&self, offset: usize, value: u32) {
        // SAFETY: as `bridge_read`, a 32-bit store.
        unsafe { core::ptr::write_volatile((self.bridges + offset) as *mut u32, value) }
    }
    fn now_ns(&self) -> u64 {
        self.counter.ticks_to_ns(crate::kernel_arch::read_cntpct())
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "none"))]
static BLOCK: tairix_sync::OnceCell<Bcm2711Pm<VolatilePmMmio>> = tairix_sync::OnceCell::new();

/// The block `fdt` describes, configured once; [`None`] for a board without
/// one, or one whose windows the direct map does not type as registers.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn configure_from_fdt(fdt: &Fdt<'_>) -> Option<&'static dyn DeviceReset> {
    let windows = pm_windows(fdt)?;
    let pm = crate::paging::registers_virt(windows.pm, PM_WINDOW_LEN)?;
    let bridges = crate::paging::registers_virt(windows.bridges, BRIDGE_WINDOW_LEN)?;
    let mmio = VolatilePmMmio {
        pm: usize::try_from(pm).ok()?,
        bridges: usize::try_from(bridges).ok()?,
        counter: tairix_arch_api::CounterRate::new(crate::kernel_arch::read_cntfrq()),
    };
    // A second call finds the first's block.
    let _ = BLOCK.set(Bcm2711Pm::new(mmio, windows.pm));
    configured()
}

/// The block [`configure_from_fdt`] configured, if any.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn configured() -> Option<&'static dyn DeviceReset> {
    let block: &'static Bcm2711Pm<VolatilePmMmio> = BLOCK.get().ok().flatten()?;
    Some(block)
}

#[cfg(test)]
#[path = "bcm2711_pm_tests.rs"]
pub(crate) mod tests;
