//! The V3D 4.x MMU — the Raspberry Pi 4's GPU's own — as a translation unit
//! whose one master is the GPU it is part of (`plans/GPU.md` GP9.4).
//!
//! A domain is a flat table of 32-bit entries, one per 4 KiB page, under the
//! MMU's address cap, with a page of its own that an access it does not map
//! is sent to. The GPU's one stream is translated through whichever domain is
//! current; none current is a table mapping nothing. The MMU is repointed
//! only with the GPU's memory traffic drained through the kernel's
//! [`DeviceReset`] line; the current domain's entries are written while that
//! traffic flows, a map then cleaning the MMU's cache and the TLB, a removal
//! confirmed by a sync's drain. A drain, clean or restart that fails leaves
//! the traffic stopped until the GPU's owner resets it, its register bridge
//! running, so the unit holds the GPU in reset only at take-over, in a reset
//! and at its owner's end, when no driver maps its registers. The MMU raises
//! no interrupt — the GPU's line is its driver's — so its sticky fault state
//! is read at every switch, sync, hold and drain. Its register and entry facts
//! are read from the GPL-2.0+ `v3d` driver; the bypass window is left as reset
//! leaves it, as that driver leaves it, and only the kernel reaches the page
//! it lies in.

#![no_std]
#![forbid(unsafe_code)]

mod table;

#[cfg(any(test, feature = "host-tests"))]
pub mod model;
#[cfg(test)]
mod tests;

use core::ops::Range;

use tairix_arch_api::{DeviceReset, PageTableFrames, ResetError, ResetLine};
use tairix_inline::ArrayVec;
use tairix_kernel_iommu_api::{
    drain_in_batches, wait_within, Access, Block32, Clock, Direction, DomainId, DomainMap,
    DomainShape, Fault, FaultReason, FaultRoute, FrameRun, Ids, IntegratedUnit, IommuError,
    IommuUnit, LostFaults, Reach, Registers, Stage, TableCoherence, TableMemory, Tables,
    UnitProfile, IO_PAGE_SIZE,
};
use tairix_sync::SpinLock;

/// The master's `compatible`: the BCM2711's V3D 4.2.
pub const COMPATIBLE: &[u8] = tairix_partids::bcm2711::V3D_COMPATIBLE;
/// The master's window the unit's registers fill a page of.
pub const WINDOW: &[u8] = tairix_partids::bcm2711::V3D_HUB_WINDOW;
/// Where in that window.
pub const WINDOW_OFFSET: u64 = 0x1000;
/// How much of it.
pub const WINDOW_LEN: u64 = 0x1000;
/// The GPU's one stream.
pub const STREAM: u32 = 0;

const MIB: u64 = 1 << 20;
/// Bits of device address the tables index.
const INPUT_BITS: u32 = 32;
/// Bits of bus address every V3D 4.x MMU names. A wider one is read only once
/// its GPU is clocked, after domains may have been mapped, so the unit
/// promises this and checks the width at each release.
const OUTPUT_BITS: u32 = 32;
/// The reach the unit promises over a bus carrying it up to `bus_limit`,
/// which its tables are placed within.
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

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Power {
    /// In reset, reaching nothing: no register is touched.
    Held,
    /// Translating.
    Running,
    /// Its memory traffic stopped, its registers reachable, where a drain,
    /// a clean or a restart failed, until its owner resets it; `drained`
    /// once every access it began is known complete.
    Stopped { drained: bool },
}

impl Power {
    const fn registers_reachable(self) -> bool {
        !matches!(self, Self::Held)
    }
}

struct Life<R> {
    regs: R,
    power: Power,
    /// How far right the refused address is held: the MMU's width past 32.
    address_shift: u32,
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
    /// Take the unit over behind `regs`, the MMU's page, holding its GPU in
    /// reset through `reset`'s `line`. Its tables come from `frames`, written
    /// back through `coherence`, since the MMU's walks do not snoop.
    /// `bus_limit` is its [`Reach::bus_limit`].
    ///
    /// # Errors
    ///
    /// [`IommuError::Exhausted`] where the blocked table and its page cannot
    /// be had within the unit's reach, and [`IommuError::Hardware`] where
    /// they cannot be written back.
    pub fn new(
        regs: R,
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
            lost: LostFaults::new(),
        })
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

    fn point(regs: &R, geometry: Geometry) -> Result<(), IommuError> {
        let page = |phys: u64| u32::try_from(phys / IO_PAGE_SIZE).map_err(|_| IommuError::Hardware);
        regs.write32(MMU_PT_PA_BASE, page(geometry.table)?)?;
        regs.write32(MMU_ADDR_CAP, ADDR_CAP_ENABLE | geometry.cap_mib)?;
        regs.write32(
            MMU_ILLEGAL_ADDR,
            ILLEGAL_ADDR_ENABLE | page(geometry.fault)?,
        )
    }

    /// Record and clear what the MMU refused since the last drain: dropped
    /// while the stream is silenced, counted lost where `pending` is full.
    fn collect(life: &mut Life<R>, lost: &LostFaults) {
        if !life.power.registers_reachable() {
            return;
        }
        let Ok(ctl) = life.regs.read32(MMU_CTL) else {
            return;
        };
        let sticky = ctl & CTL_STICKY;
        if sticky == 0 {
            return;
        }
        let address = life.regs.read32(MMU_VIO_ADDR).unwrap_or(0);
        let _ = life.regs.write32(MMU_CTL, CTL_ON | sticky);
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

    /// Leave the GPU's traffic stopped until its owner resets it; once
    /// drained, nothing it began survives to reach any domain.
    fn stop(life: &mut Life<R>, drained: bool) {
        life.power = Power::Stopped { drained };
        if drained {
            life.current = None;
        }
    }

    /// Point a running MMU at `target`, none for the blocked table, with the
    /// GPU's traffic drained and the faults its drain completed collected,
    /// and open it again. Where it falls short the GPU's traffic stays
    /// stopped until its owner resets it, its register bridge running.
    fn switch_to(
        &self,
        life: &mut Life<R>,
        target: Option<(u32, Geometry)>,
    ) -> Result<(), Shortfall> {
        if !self.drain(life) {
            Self::stop(life, false);
            return Err(Shortfall::Undrained);
        }
        let geometry = target.map_or(self.blocked.geometry(), |(_, geometry)| geometry);
        // A running MMU points at the domain current, so a sync only cleans.
        let pointed = if life.current == target {
            Ok(())
        } else {
            Self::point(&life.regs, geometry)
        };
        if pointed.and_then(|()| self.clean(&life.regs)).is_err() {
            Self::stop(life, true);
            return Err(Shortfall::Drained(IommuError::Hardware));
        }
        life.current = target;
        match self.reset.open(self.line) {
            Ok(()) => Ok(()),
            Err(ResetError::Undrained) => {
                Self::stop(life, false);
                Err(Shortfall::Drained(IommuError::Unconfirmed))
            }
            Err(ResetError::NoAnswer) => {
                Self::stop(life, true);
                Err(Shortfall::Drained(IommuError::Hardware))
            }
        }
    }

    /// Whether the GPU stopped short of a drain has completed one since,
    /// asking again.
    fn settled(&self, life: &mut Life<R>) -> bool {
        match life.power {
            Power::Stopped { drained: false } => {
                let drained = self.drain(life);
                if drained {
                    Self::stop(life, true);
                }
                drained
            }
            _ => true,
        }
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
        // A silenced stream, or traffic a failed drain or restart stopped,
        // moves nowhere until a reset, not even to where it already was.
        let running = match life.power {
            _ if life.silenced => return Err(IommuError::Hardware),
            Power::Stopped { .. } => return Err(IommuError::Hardware),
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
        if life.current.is_none() {
            return Ok(());
        }
        let power = life.power;
        let blocked = match power {
            Power::Held => Ok(()),
            Power::Running => match self.switch_to(life, None) {
                Err(Shortfall::Undrained) => Err(IommuError::Unconfirmed),
                Ok(()) | Err(Shortfall::Drained(_)) => Ok(()),
            },
            Power::Stopped { .. } if self.settled(life) => Ok(()),
            Power::Stopped { .. } => Err(IommuError::Unconfirmed),
        };
        if blocked.is_ok() {
            life.current = None;
        }
        blocked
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
                Some(end) if end <= self.memory.reach().output_limit() => {}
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
            && self.clean(&life.regs).is_err()
        {
            let drained = self.drain(&mut life);
            Self::stop(&mut life, drained);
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

/// Where a switch fell short.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Shortfall {
    /// Its drain did not complete: the MMU is as it was, and what the GPU
    /// began may still reach the domain leaving.
    Undrained,
    /// It failed once drained, so nothing the GPU began reaches the domain
    /// left: [`IommuError::Hardware`] where the GPU is stopped and drained,
    /// [`IommuError::Unconfirmed`] where its restart did not stop again.
    Drained(IommuError),
}

impl Shortfall {
    /// The unit's answer for a move that fell short.
    const fn answer(self) -> IommuError {
        match self {
            Self::Undrained => IommuError::Unconfirmed,
            Self::Drained(err) => err,
        }
    }
}

impl<R: Registers> IommuUnit for V3dUnit<'_, R> {
    fn profile(&self) -> UnitProfile {
        UnitProfile {
            tables: Tables::Walked(Stage::First),
            reach: self.memory.reach(),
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
        if life.current.is_some_and(|(id, _)| id == domain.0) {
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

    /// The current domain's removals are confirmed once the GPU's traffic is
    /// drained: a clean or restart failing after leaves it stopped, reaching
    /// nothing. Any other domain is in no cache.
    fn sync(&self, domain: DomainId) -> Result<(), IommuError> {
        if !self.domains.contains(domain.0) {
            return Err(IommuError::OutOfRange);
        }
        let mut life = self.life.lock();
        let current = life.current.filter(|&(id, _)| id == domain.0);
        match (current, life.power) {
            // Once drained, what failed after confirms no less.
            (Some(target), Power::Running) => match self.switch_to(&mut life, Some(target)) {
                Err(Shortfall::Undrained) => Err(IommuError::Unconfirmed),
                Ok(()) | Err(Shortfall::Drained(_)) => Ok(()),
            },
            (Some(_), Power::Stopped { .. }) if !self.settled(&mut life) => {
                Err(IommuError::Unconfirmed)
            }
            _ => {
                Self::collect(&mut life, &self.lost);
                Ok(())
            }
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
        let widths = life.regs.read32(MMU_DEBUG_INFO).and_then(|info| {
            let width = |shift: u32| WIDTH_BASE + ((info >> shift) & WIDTH_MASK);
            let (physical, device) = (width(PA_WIDTH_SHIFT), width(VA_WIDTH_SHIFT));
            if physical < OUTPUT_BITS || device < INPUT_BITS {
                Err(IommuError::Hardware)
            } else {
                Ok(device - INPUT_BITS)
            }
        });
        let brought_up = widths
            .map(|shift| life.address_shift = shift)
            .and_then(|()| Self::point(&life.regs, self.blocked.geometry()))
            .and_then(|()| life.regs.write32(MMU_CTL, CTL_ON | CTL_STICKY))
            .and_then(|()| life.regs.write32(MMUC_CONTROL, MMUC_ENABLE))
            .and_then(|()| self.clean(&life.regs))
            .and_then(|()| self.reset.open(self.line).map_err(|_| IommuError::Hardware));
        match brought_up {
            Ok(()) => {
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
