//! The V3D 4.x MMU — the Raspberry Pi 4's GPU's own — as a translation unit
//! whose one master is the GPU it is part of (`plans/GPU.md` GP9.4).
//!
//! A domain is a flat table of 32-bit entries, one per 4 KiB page, under the
//! MMU's address cap, with a page of its own that an access it does not map
//! is sent to. The GPU's one stream is translated through whichever domain is
//! current; none current is a table mapping nothing.
//!
//! The MMU is repointed while the GPU's traffic flows, each write leaving
//! every walk inside a table, and a switch or a removal is confirmed once its
//! cache and TLB are clean and the GPU's own status shows nothing outstanding:
//! its core's GMP counting no access, which counts every access the core
//! begins until it completes, translated or not, and its TFU, the one other
//! master the MMU translates for, idle. The memory bridge the kernel's
//! [`DeviceReset`] line stops is not cycled there: stopping it once the GPU
//! has reached memory corrupts the GMP's counts until a reset. It stops a GPU
//! still busy past a bound, until its owner resets it, and brackets a reset.
//! A failure leaves the register bridge running, so the unit holds the GPU in
//! reset only at take-over, in a reset and at its owner's end, when no driver
//! maps its registers. The MMU raises no interrupt — the GPU's line is its
//! driver's — so its sticky fault state is read at every switch, sync, hold
//! and drain. Its register and entry facts are read from the GPL-2.0+ `v3d`
//! driver; the bypass window is left as reset leaves it, as that driver leaves
//! it, and only the kernel reaches the page it lies in.

#![no_std]
#![forbid(unsafe_code)]

mod table;

#[cfg(any(test, feature = "host-tests"))]
pub mod model;
#[cfg(test)]
mod tests;

use core::ops::Range;
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_arch_api::{DeviceReset, PageTableFrames, ResetLine};
use tairix_inline::ArrayVec;
use tairix_kernel_iommu_api::{
    drain_in_batches, wait_within, Access, Block32, Clock, Direction, DomainId, DomainMap,
    DomainShape, Fault, FaultReason, FaultRoute, FrameRun, Ids, IntegratedUnit, IommuError,
    IommuUnit, LostFaults, Reach, Registers, Stage, TableCoherence, TableMemory, Tables,
    UnitProfile, IO_PAGE_SIZE,
};
use tairix_partids::bcm2711::{V3D_COMPATIBLE, V3D_CORE_WINDOW, V3D_GMP_STATUS, V3D_HUB_WINDOW};
use tairix_sync::SpinLock;

/// The master's `compatible`: the BCM2711's V3D 4.2.
pub const COMPATIBLE: &[u8] = V3D_COMPATIBLE;
/// The GPU's one stream.
pub const STREAM: u32 = 0;

/// A page of one of the master's named register windows.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Page {
    /// The window's name among the master's `reg-names`.
    pub window: &'static [u8],
    /// Where in that window the page starts.
    pub offset: u64,
}

/// The bytes of each page the unit maps.
pub const PAGE_LEN: u64 = 0x1000;
/// The MMU's registers: the unit's alone, mapped by no process.
pub const MMU_PAGE: Page = Page {
    window: V3D_HUB_WINDOW,
    offset: 0x1000,
};
/// The hub's page holding the TFU's status, which the GPU's driver maps too.
pub const HUB_PAGE: Page = Page {
    window: V3D_HUB_WINDOW,
    offset: 0,
};
/// The core's page holding the GMP's status, which the GPU's driver maps too.
pub const CORE_PAGE: Page = Page {
    window: V3D_CORE_WINDOW,
    offset: 0,
};

/// The master's register pages the unit reaches: the MMU's, which it drives,
/// and the two whose status it only reads.
pub struct Pages<R> {
    /// [`MMU_PAGE`].
    pub mmu: R,
    /// [`HUB_PAGE`].
    pub hub: R,
    /// [`CORE_PAGE`].
    pub core: R,
}

const MIB: u64 = 1 << 20;
/// Bits of device address the tables index.
const INPUT_BITS: u32 = 32;
/// Bits of bus address every V3D 4.x MMU names: all the unit promises until
/// its GPU, clocked, has said how many its own does.
const OUTPUT_BITS: u32 = 32;
/// The most a table's entry names, however wide the MMU says it is.
const ENTRY_OUTPUT_BITS: u32 = table::FRAME.trailing_ones() + IO_PAGE_SIZE.trailing_zeros();
/// The reach every unit has over a bus carrying it up to `bus_limit`, which
/// its tables are placed within.
const fn reach(bus_limit: u64) -> Reach {
    Reach {
        input_bits: INPUT_BITS,
        output_bits: OUTPUT_BITS,
        bus_limit,
    }
}
/// The cap's field: no domain reaches past 4095 MiB, so the space's last MiB
/// is no domain's.
const MAX_CAP_MIB: u32 = 4095;
static TOP_MIB: [Range<u64>; 1] = [Range {
    start: (MAX_CAP_MIB as u64) * MIB,
    end: 1 << INPUT_BITS,
}];
/// Faults kept between drains: each boundary reads at most one.
const PENDING: usize = 8;
/// How long the TLB and the MMU's cache have to clean.
const CLEAN_BOUND_NS: u64 = 10_000_000;
/// How long the GPU's traffic has to fall idle: an access completes in well
/// under a microsecond, so traffic past this is work still running.
const QUIESCE_BOUND_NS: u64 = 100_000;

// The GPU's status the unit reads, each from the start of its page.
const GMP_STATUS: usize = V3D_GMP_STATUS;
/// Reads or writes outstanding, its table loading, or counts it no longer
/// trusts: the corrupted counts seen set bits 31 and 23 too. Bits 4 and 5
/// read set on an idle GPU.
const GMP_BUSY: u32 = 0xffff_0000 | 1 << 3 | 1 << 2;
const TFU_CS: usize = 0x400;
const TFU_BUSY: u32 = 1 << 0;
const _: () = assert!(
    CORE_PAGE.offset == 0 && HUB_PAGE.offset == 0,
    "the status offsets are their windows' own"
);

// The MMU's registers, from the start of its page.
const MMUC_CONTROL: usize = 0x000;
const MMUC_ENABLE: u32 = 1 << 0;
const MMUC_FLUSH: u32 = 1 << 1;
const MMUC_FLUSHING: u32 = 1 << 2;
const MMU_CTL: usize = 0x200;
const CTL_ENABLE: u32 = 1 << 0;
const CTL_TLB_CLEAR: u32 = 1 << 2;
const CTL_TLB_CLEARING: u32 = 1 << 7;
const CTL_WRITE_VIOLATION_ABORT: u32 = 1 << 11;
const CTL_WRITE_VIOLATION: u32 = 1 << 12;
const CTL_PT_INVALID_ENABLE: u32 = 1 << 16;
const CTL_PT_INVALID_ABORT: u32 = 1 << 19;
const CTL_PT_INVALID: u32 = 1 << 20;
const CTL_CAP_EXCEEDED_ABORT: u32 = 1 << 26;
const CTL_CAP_EXCEEDED: u32 = 1 << 27;
/// Every check on, each aborting what it refuses, none interrupting.
const CTL_ON: u32 = CTL_ENABLE
    | CTL_PT_INVALID_ENABLE
    | CTL_PT_INVALID_ABORT
    | CTL_WRITE_VIOLATION_ABORT
    | CTL_CAP_EXCEEDED_ABORT;
/// The fault state, each bit cleared by writing it.
const CTL_STICKY: u32 = CTL_WRITE_VIOLATION | CTL_PT_INVALID | CTL_CAP_EXCEEDED;
const MMU_PT_PA_BASE: usize = 0x204;
const MMU_ADDR_CAP: usize = 0x214;
const ADDR_CAP_ENABLE: u32 = 1 << 31;
const MMU_ILLEGAL_ADDR: usize = 0x230;
const ILLEGAL_ADDR_ENABLE: u32 = 1 << 31;
/// The last refused address, shifted right by the MMU's width past 32 bits.
const MMU_VIO_ADDR: usize = 0x234;
const MMU_DEBUG_INFO: usize = 0x238;
const PA_WIDTH_SHIFT: u32 = 8;
const VA_WIDTH_SHIFT: u32 = 4;
const WIDTH_MASK: u32 = 0xf;
const WIDTH_BASE: u32 = 30;

/// Where the MMU is pointed for one domain.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Geometry {
    table: u64,
    cap_mib: u32,
    fault: u64,
}

/// A domain: its table and the page its unmapped accesses reach.
struct Context {
    table: Block32,
    cap_mib: u32,
    fault: Block32,
}

impl Context {
    const fn geometry(&self) -> Geometry {
        Geometry {
            table: self.table.phys(),
            cap_mib: self.cap_mib,
            fault: self.fault.phys(),
        }
    }
}

/// The GPU's state as the unit drives it. Stopped, its memory traffic stays
/// stopped and its registers reachable until its owner resets it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Power {
    /// In reset, reaching nothing: no register is touched.
    Held,
    /// Translating.
    Running,
    /// Stopped with every access it began complete.
    Drained,
    /// Stopped short of that: the current domain may still be reached, and
    /// `left`, one a switch was leaving.
    Undrained { left: Option<u32> },
}

impl Power {
    const fn registers_reachable(self) -> bool {
        !matches!(self, Self::Held)
    }
}

struct Life<R> {
    regs: Pages<R>,
    power: Power,
    /// How far right the refused address is held: the MMU's width past 32.
    address_shift: u32,
    /// The domain the MMU points at, none for the blocked table.
    current: Option<(u32, Geometry)>,
    /// The kernel silenced the stream: its faults go unrecorded, and its
    /// owner makes no domain current, until the GPU is next held.
    silenced: bool,
    ids: Ids,
    pending: ArrayVec<Fault, PENDING>,
}

/// One V3D MMU, its GPU held in reset until its owner first resets it.
pub struct V3dUnit<'f, R: Registers> {
    memory: TableMemory<'f>,
    clock: &'f dyn Clock,
    reset: &'f dyn DeviceReset,
    line: ResetLine,
    domains: DomainMap<Context>,
    /// No domain current: a table mapping nothing, and its own page.
    blocked: Context,
    life: SpinLock<Life<R>>,
    /// Bits of bus address the MMU names, as far as it has said: never fewer
    /// than it once did.
    output_bits: AtomicU32,
    /// Faults refused that `pending` had no room for.
    lost: LostFaults,
}

/// The table order and cap of a domain of IOVAs below `aperture`: the
/// smallest block holding its entries and a MiB more, the cap filling the
/// block short of that MiB.
fn shape(aperture: u64) -> Result<(u32, u32), IommuError> {
    let aperture = aperture.min(u64::from(MAX_CAP_MIB) * MIB);
    if aperture < 2 * IO_PAGE_SIZE {
        return Err(IommuError::OutOfRange);
    }
    let mib = aperture.div_ceil(MIB) + 1;
    let frames = (mib * table::BYTES_PER_MIB).div_ceil(IO_PAGE_SIZE);
    let order = frames.next_power_of_two().trailing_zeros();
    let covered = (IO_PAGE_SIZE << order) / table::BYTES_PER_MIB;
    let cap = u32::try_from(covered - 1)
        .map_err(|_| IommuError::OutOfRange)?
        .min(MAX_CAP_MIB);
    Ok((order, cap))
}

impl<'f, R: Registers> V3dUnit<'f, R> {
    /// Take the unit over behind `regs`, holding its GPU in reset through
    /// `reset`'s `line`. Its tables come from `frames`, written back through
    /// `coherence`, since the MMU's walks do not snoop. `bus_limit` is its
    /// [`Reach::bus_limit`].
    ///
    /// # Errors
    ///
    /// [`IommuError::Exhausted`] where the blocked table and its page cannot
    /// be had within the unit's reach, and [`IommuError::Hardware`] where
    /// they cannot be written back.
    pub fn new(
        regs: Pages<R>,
        frames: &'f dyn PageTableFrames,
        coherence: &'f dyn TableCoherence,
        clock: &'f dyn Clock,
        reset: &'f dyn DeviceReset,
        line: ResetLine,
        bus_limit: u64,
    ) -> Result<Self, IommuError> {
        reset.hold(line);
        let memory = TableMemory::new(frames, Some(coherence), reach(bus_limit));
        let (order, cap_mib) = shape(2 * IO_PAGE_SIZE)?;
        let blocked = Self::context(&memory, order, cap_mib)?;
        Ok(Self {
            memory,
            clock,
            reset,
            line,
            domains: DomainMap::new(),
            blocked,
            life: SpinLock::new(Life {
                regs,
                power: Power::Held,
                address_shift: 0,
                current: None,
                silenced: false,
                // Every id but none a 32-bit field cannot hold.
                ids: Ids::new(0, u32::MAX),
                pending: ArrayVec::new(),
            }),
            output_bits: AtomicU32::new(OUTPUT_BITS),
            lost: LostFaults::new(),
        })
    }

    /// What the unit translates to: past what its tables are placed within
    /// once its MMU has said it names more.
    fn reach(&self) -> Reach {
        Reach {
            output_bits: self.output_bits.load(Ordering::Relaxed),
            ..self.memory.reach()
        }
    }

    fn context(memory: &TableMemory<'_>, order: u32, cap_mib: u32) -> Result<Context, IommuError> {
        let table = memory.alloc_block32(order)?;
        let fault = match memory.alloc_block32(0) {
            Ok(fault) => fault,
            Err(err) => {
                memory.free_block32(table);
                return Err(err);
            }
        };
        Ok(Context {
            table,
            cap_mib,
            fault,
        })
    }

    /// Zero `page` and write it back: what the GPU's refused writes left
    /// there is no later reader's.
    fn scrub(&self, page: &Block32) -> Result<(), IommuError> {
        let entries = self.memory.entries32(page)?;
        for index in 0..page.entries() {
            entries.write(index, 0)?;
        }
        self.memory.publish_block32(page, 0, page.entries())
    }

    /// Clean the MMU's cache, then the TLB, which refills through it, of
    /// every translation, keeping the fault state for its drain.
    fn clean(&self, regs: &R) -> Result<(), IommuError> {
        let idle = |offset: usize, busy: u32| {
            wait_within(self.clock, CLEAN_BOUND_NS, || {
                Ok(regs.read32(offset)? & busy == 0)
            })
        };
        regs.write32(MMUC_CONTROL, MMUC_ENABLE | MMUC_FLUSH)?;
        idle(MMUC_CONTROL, MMUC_FLUSHING)?;
        regs.write32(MMU_CTL, CTL_ON | CTL_TLB_CLEAR)?;
        idle(MMU_CTL, CTL_TLB_CLEARING)
    }

    /// Point the MMU from a domain capped at `from_mib` to `to`. Traffic may
    /// walk between the writes, so a cap that shrinks is written first and
    /// one that grows last: no walk reads past the table it is in.
    fn point(regs: &R, from_mib: u32, to: Geometry) -> Result<(), IommuError> {
        let page = |phys: u64| u32::try_from(phys / IO_PAGE_SIZE).map_err(|_| IommuError::Hardware);
        let (table, fault) = (page(to.table)?, page(to.fault)?);
        let cap = || regs.write32(MMU_ADDR_CAP, ADDR_CAP_ENABLE | to.cap_mib);
        if to.cap_mib <= from_mib {
            cap()?;
        }
        regs.write32(MMU_PT_PA_BASE, table)?;
        regs.write32(MMU_ILLEGAL_ADDR, ILLEGAL_ADDR_ENABLE | fault)?;
        if to.cap_mib > from_mib {
            cap()?;
        }
        Ok(())
    }

    /// Where the MMU points: the current domain, or the blocked table.
    fn pointed(&self, life: &Life<R>) -> Geometry {
        life.current
            .map_or(self.blocked.geometry(), |(_, geometry)| geometry)
    }

    /// Whether the GPU may reach `domain`: the current one, or one a switch
    /// stopped short of a drain was leaving.
    fn reached(life: &Life<R>, domain: u32) -> bool {
        life.current.is_some_and(|(id, _)| id == domain)
            || life.power == Power::Undrained { left: Some(domain) }
    }

    /// Whether the GPU may reach any domain at all.
    fn reaches_any(life: &Life<R>) -> bool {
        life.current.is_some() || matches!(life.power, Power::Undrained { left: Some(_) })
    }

    /// Record and clear what the MMU refused since it was last read: dropped
    /// while the stream is silenced, counted lost where `pending` is full.
    fn collect(life: &mut Life<R>, lost: &LostFaults) {
        if !life.power.registers_reachable() {
            return;
        }
        let mmu = &life.regs.mmu;
        let Ok(ctl) = mmu.read32(MMU_CTL) else {
            return;
        };
        let sticky = ctl & CTL_STICKY;
        if sticky == 0 {
            return;
        }
        let address = mmu.read32(MMU_VIO_ADDR).unwrap_or(0);
        let _ = mmu.write32(MMU_CTL, CTL_ON | sticky);
        if life.silenced {
            return;
        }
        let violation = sticky & CTL_WRITE_VIOLATION != 0;
        let reason = match (life.current, violation) {
            (None, _) => FaultReason::Blocked,
            (Some(_), true) => FaultReason::Denied,
            (Some(_), false) => FaultReason::Unmapped,
        };
        let fault = Fault {
            stream: STREAM,
            iova: (u64::from(address) << life.address_shift) & !(IO_PAGE_SIZE - 1),
            // Only a write violation says which way the access went.
            direction: violation.then_some(Direction::Write),
            reason,
        };
        // A full queue keeps the oldest: the drain is due.
        if life.pending.try_push(fault).is_err() {
            lost.count(1);
        }
    }

    /// Stop the GPU's memory traffic, answering whether every access it began
    /// has completed; what the drain completed is refused before the fault
    /// state is read.
    fn drain(&self, life: &mut Life<R>) -> bool {
        let drained = self.reset.drain(self.line).is_ok();
        Self::collect(life, &self.lost);
        drained
    }

    fn hold(&self, life: &mut Life<R>) {
        if life.power.registers_reachable() {
            self.drain(life);
        }
        self.reset.hold(self.line);
        life.power = Power::Held;
        life.current = None;
        // Lifted only once the drain has dropped what it raised meanwhile.
        life.silenced = false;
    }

    /// Nothing the GPU began survives to reach any domain.
    fn drained(life: &mut Life<R>) {
        life.power = Power::Drained;
        life.current = None;
    }

    /// Stop the GPU's traffic until its owner resets it, `left` the domain
    /// a switch was leaving, answering where that leaves the switch.
    fn contain(&self, life: &mut Life<R>, left: Option<u32>) -> Shortfall {
        if self.drain(life) {
            Self::drained(life);
            Shortfall::Drained
        } else {
            life.power = Power::Undrained { left };
            Shortfall::Undrained
        }
    }

    /// Wait for the GPU's traffic to fall idle: its core's GMP counting no
    /// access outstanding and its TFU running nothing.
    fn quiesce(&self, regs: &Pages<R>) -> Result<(), IommuError> {
        wait_within(self.clock, QUIESCE_BOUND_NS, || {
            Ok(regs.core.read32(GMP_STATUS)? & GMP_BUSY == 0
                && regs.hub.read32(TFU_CS)? & TFU_BUSY == 0)
        })
    }

    /// Clean the MMU, then wait for the GPU to fall idle: no access
    /// translated before the clean is then outstanding, and the faults the
    /// GPU raised are collected.
    fn confirm(&self, life: &mut Life<R>) -> Result<(), IommuError> {
        self.clean(&life.regs.mmu)?;
        self.quiesce(&life.regs)?;
        Self::collect(life, &self.lost);
        Ok(())
    }

    /// Point a running MMU at `target`, none for the blocked table, from an
    /// idle GPU whose faults are first collected as the domain's it leaves,
    /// and confirm it. Where it falls short the GPU's traffic stays stopped
    /// until its owner resets it, its register bridge running.
    fn switch_to(
        &self,
        life: &mut Life<R>,
        target: Option<(u32, Geometry)>,
    ) -> Result<(), Shortfall> {
        if self.quiesce(&life.regs).is_err() {
            return Err(self.contain(life, None));
        }
        Self::collect(life, &self.lost);
        let from = self.pointed(life);
        let to = target.map_or(self.blocked.geometry(), |(_, geometry)| geometry);
        let left = life.current.map(|(id, _)| id);
        // From the first write the MMU may walk either domain's table.
        life.current = target;
        if Self::point(&life.regs.mmu, from.cap_mib, to)
            .and_then(|()| self.confirm(life))
            .is_err()
        {
            return Err(self.contain(life, left));
        }
        Ok(())
    }

    /// Whether the GPU stopped short of a drain has completed one since,
    /// asking again.
    fn settled(&self, life: &mut Life<R>) -> bool {
        let drained = self.drain(life);
        if drained {
            Self::drained(life);
        }
        drained
    }

    /// Move the GPU's traffic to `domain` from whichever domain it is in, or
    /// where `from_none`, only from none.
    fn move_to(&self, domain: DomainId, from_none: bool) -> Result<(), IommuError> {
        // Read under the lock its destruction takes, so it is not freed
        // before the MMU is pointed at it.
        let mut life = self.life.lock();
        let geometry = self
            .domains
            .with(domain.0, |context| Ok(context.geometry()))?;
        // A silenced stream, or traffic a failed switch stopped, moves
        // nowhere until a reset, not even to where it already was.
        let running = match life.power {
            _ if life.silenced => return Err(IommuError::Hardware),
            Power::Drained | Power::Undrained { .. } => return Err(IommuError::Hardware),
            Power::Held => false,
            Power::Running => true,
        };
        match life.current {
            Some((id, _)) if id == domain.0 => return Ok(()),
            Some(_) if from_none => return Err(IommuError::StreamBusy),
            _ => {}
        }
        if running {
            self.switch_to(&mut life, Some((domain.0, geometry)))
                .map_err(Shortfall::answer)
        } else {
            life.current = Some((domain.0, geometry));
            Ok(())
        }
    }

    /// Move the GPU's traffic to the blocked table: confirmed once nothing
    /// the GPU began can reach the domain it leaves, even where the switch
    /// then fails.
    fn move_to_blocked(&self, life: &mut Life<R>) -> Result<(), IommuError> {
        if !Self::reaches_any(life) {
            return Ok(());
        }
        let blocked = match life.power {
            Power::Held | Power::Drained => true,
            Power::Running => self.switch_to(life, None) != Err(Shortfall::Undrained),
            Power::Undrained { .. } => self.settled(life),
        };
        if !blocked {
            return Err(IommuError::Unconfirmed);
        }
        life.current = None;
        Ok(())
    }

    /// Install `runs`, each a physical address and a length, back to back
    /// from `iova` in `domain` under one hold of its table, then clean the
    /// MMU's cache and the TLB once where the GPU's traffic walks it: they
    /// may hold the entries as they were, absent. One that will not clean
    /// stops the GPU, and the refused map takes back what it wrote.
    fn map_published(
        &self,
        domain: DomainId,
        iova: u64,
        runs: impl Iterator<Item = (u64, u64)> + Clone,
        access: Access,
    ) -> Result<(), IommuError> {
        let mut len: u64 = 0;
        for (phys, bytes) in runs.clone() {
            match phys.checked_add(bytes) {
                Some(end) if end <= self.reach().output_limit() => {}
                _ => return Err(IommuError::OutOfRange),
            }
            len = len.checked_add(bytes).ok_or(IommuError::OutOfRange)?;
        }
        self.domains.with(domain.0, |context| {
            table::map(
                &self.memory,
                &context.table,
                context.cap_mib,
                iova,
                runs,
                access,
            )
        })?;
        let mut life = self.life.lock();
        if life.power == Power::Running
            && life.current.is_some_and(|(id, _)| id == domain.0)
            && self.clean(&life.regs.mmu).is_err()
        {
            self.contain(&mut life, None);
            drop(life);
            let removed = self.domains.with(domain.0, |context| {
                table::unmap(&self.memory, &context.table, context.cap_mib, iova, len)
            });
            return Err(if removed.is_ok() {
                IommuError::Hardware
            } else {
                IommuError::Unconfirmed
            });
        }
        Ok(())
    }
}

/// Where a switch fell short, the GPU's traffic stopped.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Shortfall {
    /// Drained: nothing the GPU began reaches any domain.
    Drained,
    /// Not drained: what the GPU began may still reach the domain left and
    /// the one arrived in.
    Undrained,
}

impl Shortfall {
    /// The unit's answer for a move that fell short.
    const fn answer(self) -> IommuError {
        match self {
            Self::Drained => IommuError::Hardware,
            Self::Undrained => IommuError::Unconfirmed,
        }
    }
}

impl<R: Registers> IommuUnit for V3dUnit<'_, R> {
    fn profile(&self) -> UnitProfile {
        UnitProfile {
            tables: Tables::Walked(Stage::First),
            reach: self.reach(),
            reserved: &TOP_MIB,
            write_only: false,
        }
    }

    /// The GPU stays held until its owner first resets it.
    fn enable(&self) -> Result<(), IommuError> {
        Ok(())
    }

    fn create_domain(&self, aperture: u64) -> Result<DomainId, IommuError> {
        let (order, cap_mib) = shape(aperture)?;
        let id = self.life.lock().ids.take().ok_or(IommuError::Exhausted)?;
        let made = Self::context(&self.memory, order, cap_mib).and_then(|context| {
            self.domains.insert(id, context).map_err(|(err, context)| {
                self.memory.free_block32(context.table);
                self.memory.free_block32(context.fault);
                err
            })
        });
        if let Err(err) = made {
            self.life.lock().ids.release(id, true);
            return Err(err);
        }
        Ok(DomainId(id))
    }

    /// A domain not current is in no cache: the switch away cleaned it. Its
    /// page is scrubbed while it is still the domain's, so one that cannot
    /// be is kept.
    fn destroy_domain(&self, domain: DomainId) -> Result<(), IommuError> {
        let mut life = self.life.lock();
        if Self::reached(&life, domain.0) {
            return Err(IommuError::DomainBusy);
        }
        self.domains
            .with(domain.0, |context| self.scrub(&context.fault))?;
        let context = self
            .domains
            .remove(domain.0)
            .ok_or(IommuError::OutOfRange)?;
        life.ids.release(domain.0, true);
        drop(life);
        self.memory.free_block32(context.table);
        self.memory.free_block32(context.fault);
        Ok(())
    }

    fn attach(&self, stream: u32, domain: DomainId) -> Result<(), IommuError> {
        if stream != STREAM {
            return Err(IommuError::OutOfRange);
        }
        self.move_to(domain, true)
    }

    /// Confirmed once nothing the GPU began can reach the domain it leaves,
    /// even where the switch to the blocked table then fails.
    fn block(&self, stream: u32) -> Result<(), IommuError> {
        if stream != STREAM {
            return Err(IommuError::OutOfRange);
        }
        self.move_to_blocked(&mut self.life.lock())
    }

    /// Silenced under the hold that blocks it, so no switch lands between.
    fn silence(&self, stream: u32) -> Result<(), IommuError> {
        if stream != STREAM {
            return Err(IommuError::OutOfRange);
        }
        let mut life = self.life.lock();
        self.move_to_blocked(&mut life)?;
        // A held GPU reaches nothing, and the reset that releases it starts
        // its stream afresh.
        life.silenced = life.power != Power::Held;
        Ok(())
    }

    fn map(
        &self,
        domain: DomainId,
        iova: u64,
        phys: u64,
        len: u64,
        access: Access,
    ) -> Result<(), IommuError> {
        self.map_published(domain, iova, core::iter::once((phys, len)), access)
    }

    /// Every run under one hold of the domain's table, cleaned once.
    fn map_runs(
        &self,
        domain: DomainId,
        iova: u64,
        runs: &[FrameRun],
        access: Access,
    ) -> Result<(), IommuError> {
        self.map_published(
            domain,
            iova,
            runs.iter().map(|run| (run.phys, run.bytes())),
            access,
        )
    }

    fn unmap(&self, domain: DomainId, iova: u64, len: u64) -> Result<(), IommuError> {
        self.domains.with(domain.0, |context| {
            table::unmap(&self.memory, &context.table, context.cap_mib, iova, len)
        })
    }

    /// The current domain's removals are confirmed once its caches are clean
    /// and the GPU idle, or its traffic drained where it is not. Any other
    /// domain is in no cache.
    fn sync(&self, domain: DomainId) -> Result<(), IommuError> {
        if !self.domains.contains(domain.0) {
            return Err(IommuError::OutOfRange);
        }
        let mut life = self.life.lock();
        if !Self::reached(&life, domain.0) {
            Self::collect(&mut life, &self.lost);
            return Ok(());
        }
        let confirmed = match life.power {
            Power::Held | Power::Drained => true,
            Power::Running => {
                self.confirm(&mut life).is_ok()
                    || self.contain(&mut life, None) == Shortfall::Drained
            }
            Power::Undrained { .. } => self.settled(&mut life),
        };
        if confirmed {
            Ok(())
        } else {
            Err(IommuError::Unconfirmed)
        }
    }

    /// The GPU's interrupt is its driver's.
    fn route_faults(&self, route: FaultRoute) -> Result<(), IommuError> {
        let _ = route;
        Err(IommuError::OutOfRange)
    }

    fn unroute_faults(&self) -> Result<(), IommuError> {
        Ok(())
    }

    /// Taken under the lock and handed over with it released, since what the
    /// sink does about a fault may be to silence the stream.
    fn drain_faults(&self, sink: &mut dyn FnMut(Fault)) -> bool {
        drain_in_batches(
            PENDING,
            |batch| {
                let mut life = self.life.lock();
                Self::collect(&mut life, &self.lost);
                while let Some(&fault) = life.pending.first() {
                    if batch.try_push(fault).is_err() {
                        return true;
                    }
                    life.pending.remove(0);
                }
                false
            },
            sink,
        )
    }

    fn take_lost_faults(&self) -> u64 {
        self.lost.take()
    }

    fn integrated(&self) -> Option<&dyn IntegratedUnit> {
        Some(self)
    }
}

impl<R: Registers> IntegratedUnit for V3dUnit<'_, R> {
    /// The blocked table's page is scrubbed while the GPU is held: an
    /// earlier owner's refused writes may have landed there.
    fn reset_master(&self) -> Result<(), IommuError> {
        let mut life = self.life.lock();
        self.hold(&mut life);
        self.scrub(&self.blocked.fault)?;
        self.reset
            .release(self.line)
            .map_err(|_| IommuError::Hardware)?;
        let mmu = &life.regs.mmu;
        let brought_up = mmu.read32(MMU_DEBUG_INFO).and_then(|info| {
            let width = |shift: u32| WIDTH_BASE + ((info >> shift) & WIDTH_MASK);
            let physical = width(PA_WIDTH_SHIFT).min(ENTRY_OUTPUT_BITS);
            let device = width(VA_WIDTH_SHIFT);
            if physical < self.output_bits.load(Ordering::Relaxed) || device < INPUT_BITS {
                return Err(IommuError::Hardware);
            }
            // Its traffic is stopped until the open, so no walk sees the order.
            let blocked = self.blocked.geometry();
            Self::point(mmu, blocked.cap_mib, blocked)?;
            mmu.write32(MMU_CTL, CTL_ON | CTL_STICKY)?;
            mmu.write32(MMUC_CONTROL, MMUC_ENABLE)?;
            self.clean(mmu)?;
            self.reset
                .open(self.line)
                .map_err(|_| IommuError::Hardware)?;
            Ok((physical, device - INPUT_BITS))
        });
        match brought_up {
            Ok((physical, shift)) => {
                self.output_bits.store(physical, Ordering::Relaxed);
                life.address_shift = shift;
                life.power = Power::Running;
                Ok(())
            }
            Err(err) => {
                self.reset.hold(self.line);
                Err(err)
            }
        }
    }

    fn hold_master(&self) {
        let mut life = self.life.lock();
        self.hold(&mut life);
    }

    /// One drain from the domain the GPU leaves to the one it arrives in.
    fn switch(&self, stream: u32, domain: DomainId) -> Result<(), IommuError> {
        if stream != STREAM {
            return Err(IommuError::OutOfRange);
        }
        self.move_to(domain, false)
    }

    /// Every MiB under its cap, and its table and the page its unmapped
    /// accesses reach: what [`IommuUnit::create_domain`] makes for the same
    /// aperture.
    fn domain_shape(&self, aperture: u64) -> Result<DomainShape, IommuError> {
        let (order, cap_mib) = shape(aperture)?;
        Ok(DomainShape {
            reach: u64::from(cap_mib) * MIB,
            bytes: (IO_PAGE_SIZE << order) + IO_PAGE_SIZE,
        })
    }
}
