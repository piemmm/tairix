//! A register-level model of the V3D's MMU, its reset line, the GPU's
//! accesses through it and the status the GPU states of them, written from
//! the reading the crate states. Its TLB refills through its MMU cache, which
//! reads table memory only as it was last written back; both cache absent
//! entries too, and a TLB clear or an MMU-cache flush takes effect only once
//! its busy bit has been read set a few times. A bridge stopped once the GPU
//! has reached memory since its reset corrupts the GMP's counts until a
//! reset, as the hardware's do. It fails any register access while the GPU
//! is held, any write to a register its driver drives, and any walk outside
//! the live table the MMU names, traffic walking at every register access.

extern crate std;

use std::boxed::Box;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::vec::Vec;

use tairix_abi::HwNode;
use tairix_arch_api::{DeviceReset, ResetError, ResetLine};
use tairix_kernel_iommu_api::conformance::TranslationProbe;
use tairix_kernel_iommu_api::hostmem::HostFrames;
use tairix_kernel_iommu_api::{IommuError, Registers, TableCoherence, IO_PAGE_SIZE, TABLE_BYTES};

use crate::table::{FRAME, VALID, WRITABLE};
use crate::{
    Pages, ADDR_CAP_ENABLE, CTL_CAP_EXCEEDED, CTL_ENABLE, CTL_PT_INVALID, CTL_STICKY,
    CTL_TLB_CLEAR, CTL_TLB_CLEARING, CTL_WRITE_VIOLATION, GMP_STATUS, ILLEGAL_ADDR_ENABLE, MIB,
    MMUC_CONTROL, MMUC_ENABLE, MMUC_FLUSH, MMUC_FLUSHING, MMU_ADDR_CAP, MMU_CTL, MMU_DEBUG_INFO,
    MMU_ILLEGAL_ADDR, MMU_PT_PA_BASE, MMU_VIO_ADDR, PAGE_LEN, PA_WIDTH_SHIFT, STREAM, TFU_BUSY,
    TFU_CS, VA_WIDTH_SHIFT,
};

/// Reads of its busy bit a TLB clear or an MMU-cache flush stays set for.
const CLEAN_READS: u32 = 2;

/// The GMP's status idle, as the hardware reads it.
const GMP_IDLE: u32 = 0x30;
/// One read outstanding.
const GMP_READING: u32 = GMP_IDLE | 1 << 16;
/// Its counts corrupted, as the hardware read them once a bridge stopped
/// after it had worked: below zero, their overflow flagged.
const GMP_CORRUPTED: u32 = 0xE2FE_0034;
/// Reads of a status that stay busy for ever.
pub(crate) const NEVER: u32 = u32::MAX;

/// What a refused write leaves in the page it was sent to.
pub(crate) const STRAY: [u8; 4] = [0xA5; 4];

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Held,
    Released,
    Open,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Event {
    Hold,
    Release,
    Open,
    Drain,
    /// The register named written: the table, the cap or the fault page.
    Point(usize),
    /// An MMU-cache flush asked for.
    Flush,
    /// A TLB clear asked for.
    Clear,
}

/// The GMP's counts of the accesses it has outstanding.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Gmp {
    /// Sound, stating accesses outstanding for this many reads of its status
    /// more, or for ever at [`NEVER`].
    Sound(u32),
    /// Corrupted by a bridge stopped once the GPU reached memory, until a
    /// reset.
    Corrupted,
}

/// How the MMU reads its address cap.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum CapReading {
    /// The cap's own MiB lies past the domain.
    Exclusive,
    /// The cap's own MiB lies inside it.
    Inclusive,
}

/// What a test makes the GPU do wrong.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Faults {
    /// Its clock is stopped, so no bridge answers.
    pub(crate) unclocked: bool,
    /// Its memory bridge never drains.
    pub(crate) stalled: bool,
    /// A TLB clear and an MMU-cache flush never complete.
    pub(crate) stuck: bool,
    /// What its memory bridge answers a restart with.
    pub(crate) restart: Result<(), ResetError>,
}

pub(crate) struct State {
    pub(crate) phase: Phase,
    pub(crate) faults: Faults,
    pub(crate) cap_reading: CapReading,
    /// A page the GPU reads at each register access while its traffic
    /// flows, which the GMP counts outstanding throughout.
    pub(crate) traffic: Option<u64>,
    /// A page the GPU starts reading as `traffic` once the unit's first
    /// repointing write lands, as a driver racing a switch would.
    pub(crate) race: Option<u64>,
    /// The GPU reached memory since its reset.
    worked: bool,
    pub(crate) gmp: Gmp,
    /// Reads of the TFU's status left that state it busy, or [`NEVER`].
    pub(crate) tfu_busy: u32,
    /// Write-backs refused before the next one is made.
    pub(crate) refused_write_backs: u32,
    /// `MMU_DEBUG_INFO`'s physical and device width fields.
    pub(crate) widths: (u32, u32),
    pub(crate) log: Vec<Event>,
    /// Registers read so far.
    pub(crate) reads: usize,
    /// The pages refused accesses were sent to.
    pub(crate) redirected: Vec<u64>,
    pt_base: u32,
    cap: u32,
    illegal: u32,
    ctl: u32,
    mmuc: u32,
    vio_addr: u32,
    /// Reads of its busy bit left before the TLB clear, or the MMU-cache
    /// flush, under way completes.
    clearing: u32,
    flushing: u32,
    /// Entries by device page.
    tlb: HashMap<u64, u32>,
    /// Entries by the address they were read from.
    mmu_cache: HashMap<u64, u32>,
    /// Table memory as the walker sees it, by page.
    shadow: HashMap<u64, Box<Written>>,
}

/// 4-byte entries in a page of table memory.
const PAGE_ENTRIES: usize = TABLE_BYTES / 4;

/// A page of table memory as last written back, and which of its entries
/// ever were.
struct Written {
    bytes: [u8; TABLE_BYTES],
    entries: [u64; PAGE_ENTRIES / 64],
}

impl Written {
    fn entry(&self, index: usize) -> Option<u32> {
        let at = index * 4;
        (self.entries[index / 64] & (1 << (index % 64)) != 0).then(|| {
            u32::from_le_bytes(self.bytes[at..at + 4].try_into().expect("an entry's bytes"))
        })
    }
}

impl State {
    fn reset(&mut self) {
        self.traffic = None;
        self.race = None;
        self.worked = false;
        self.gmp = Gmp::Sound(0);
        self.tfu_busy = 0;
        self.pt_base = 0;
        self.cap = 0;
        self.illegal = 0;
        self.ctl = 0;
        self.mmuc = 0;
        self.vio_addr = 0;
        self.clearing = 0;
        self.flushing = 0;
        self.tlb.clear();
        self.mmu_cache.clear();
    }

    /// The entry the walker reads at `address`, if it was ever written back.
    fn walked(&self, address: u64) -> Option<u32> {
        let page = address & !(IO_PAGE_SIZE - 1);
        let index = usize::try_from(address - page).expect("an offset in a page") / 4;
        self.shadow.get(&page)?.entry(index)
    }

    /// Whether the GMP counts accesses outstanding.
    const fn counting(&self) -> bool {
        self.traffic.is_some() || !matches!(self.gmp, Gmp::Sound(0))
    }

    /// One read of a status busy for `left` reads more, or for ever.
    fn busy_for(left: &mut u32) -> bool {
        match *left {
            0 => false,
            NEVER => true,
            reads => {
                *left = reads - 1;
                true
            }
        }
    }

    fn gmp_status(&mut self) -> u32 {
        let Gmp::Sound(left) = &mut self.gmp else {
            return GMP_CORRUPTED;
        };
        if self.traffic.is_some() || Self::busy_for(left) {
            GMP_READING
        } else {
            GMP_IDLE
        }
    }

    /// One read of a busy bit whose operation has `left` reads to go: set
    /// while it is under way, the operation completing at its last.
    fn busy(left: &mut u32, stuck: bool) -> (bool, bool) {
        if stuck {
            return (true, false);
        }
        match *left {
            0 => (false, false),
            reads => {
                *left = reads - 1;
                (true, reads == 1)
            }
        }
    }
}

/// The MMU, its reset line and the GPU behind them, over host frames.
pub struct Model<'f> {
    frames: &'f HostFrames,
    state: Mutex<State>,
}

impl<'f> Model<'f> {
    /// A GPU held in reset with its clock running, over `frames`.
    #[must_use]
    pub fn new(frames: &'f HostFrames) -> Self {
        Self {
            frames,
            state: Mutex::new(State {
                phase: Phase::Held,
                faults: Faults {
                    unclocked: false,
                    stalled: false,
                    stuck: false,
                    restart: Ok(()),
                },
                cap_reading: CapReading::Exclusive,
                traffic: None,
                race: None,
                worked: false,
                gmp: Gmp::Sound(0),
                tfu_busy: 0,
                refused_write_backs: 0,
                widths: (2, 2),
                log: Vec::new(),
                reads: 0,
                redirected: Vec::new(),
                pt_base: 0,
                cap: 0,
                illegal: 0,
                ctl: 0,
                mmuc: 0,
                vio_addr: 0,
                clearing: 0,
                flushing: 0,
                tlb: HashMap::new(),
                mmu_cache: HashMap::new(),
                shadow: HashMap::new(),
            }),
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("model lock")
    }

    /// The frames its tables come from.
    #[must_use]
    pub const fn frames(&self) -> &'f HostFrames {
        self.frames
    }

    /// The pages of its registers the unit maps.
    #[must_use]
    pub const fn pages(&self) -> Pages<View<'_>> {
        Pages {
            mmu: View {
                model: self,
                window: Window::Mmu,
            },
            hub: View {
                model: self,
                window: Window::Hub,
            },
            core: View {
                model: self,
                window: Window::Core,
            },
        }
    }

    /// The 32-bit entry the walker sees at `address`, in a block its frames
    /// still hold.
    #[cfg(test)]
    pub(crate) fn seen(&self, address: u64) -> Option<u32> {
        self.frames
            .block_base(address)
            .and_then(|_| self.state().walked(address))
    }

    /// `stream`'s access to `iova` as the GPU makes it.
    fn walk(&self, state: &mut State, stream: u32, iova: u64, write: bool) -> Option<u64> {
        if stream != STREAM || state.phase != Phase::Open {
            return None;
        }
        state.worked = true;
        if state.ctl & CTL_ENABLE == 0 {
            return Some(iova);
        }
        let cap =
            u64::from(state.cap & 0xfff) + u64::from(state.cap_reading == CapReading::Inclusive);
        if state.cap & ADDR_CAP_ENABLE != 0 && iova >= cap * MIB {
            return self.refuse(state, iova, write, CTL_CAP_EXCEEDED);
        }
        let page = iova / IO_PAGE_SIZE;
        let entry = if let Some(&cached) = state.tlb.get(&page) {
            cached
        } else {
            let table = u64::from(state.pt_base) * IO_PAGE_SIZE;
            let at = table + page * 4;
            let entry = if let Some(&cached) = state.mmu_cache.get(&at) {
                cached
            } else {
                assert_eq!(
                    self.frames.block_base(at),
                    Some(table),
                    "the walker read outside the table the MMU names"
                );
                let walked = state
                    .walked(at)
                    .expect("the walker read table memory never written back");
                if state.mmuc & MMUC_ENABLE != 0 {
                    state.mmu_cache.insert(at, walked);
                }
                walked
            };
            state.tlb.insert(page, entry);
            entry
        };
        if entry & VALID == 0 {
            return self.refuse(state, iova, write, CTL_PT_INVALID);
        }
        if write && entry & WRITABLE == 0 {
            return self.refuse(state, iova, write, CTL_WRITE_VIOLATION);
        }
        Some(u64::from(entry & FRAME) * IO_PAGE_SIZE + iova % IO_PAGE_SIZE)
    }

    /// Refuse an access as the MMU does: its fault state set, the access sent
    /// to the page the MMU names, a write leaving [`STRAY`] there.
    fn refuse(&self, state: &mut State, iova: u64, write: bool, kind: u32) -> Option<u64> {
        state.ctl |= kind;
        let shift = (state.widths.1 + crate::WIDTH_BASE).saturating_sub(crate::INPUT_BITS);
        state.vio_addr = u32::try_from(iova >> shift).expect("an address the MMU holds");
        if state.illegal & ILLEGAL_ADDR_ENABLE != 0 {
            let page = u64::from(state.illegal & !ILLEGAL_ADDR_ENABLE) * IO_PAGE_SIZE;
            state.redirected.push(page);
            if write {
                assert!(
                    self.frames
                        .write_bytes(page + ((iova % IO_PAGE_SIZE) & !3), &STRAY),
                    "a refused write was sent to memory its frames no longer hold"
                );
            }
        }
        None
    }
}

/// Which page of the GPU's registers a view reaches.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Window {
    Mmu,
    Hub,
    Core,
}

/// One page of the model's registers, as the unit maps it.
pub struct View<'m> {
    model: &'m Model<'m>,
    window: Window,
}

impl View<'_> {
    fn mmu_read(state: &mut State, offset: usize) -> u32 {
        match offset {
            MMUC_CONTROL => {
                let stuck = state.faults.stuck;
                let (busy, done) = State::busy(&mut state.flushing, stuck);
                if done {
                    state.mmu_cache.clear();
                }
                state.mmuc | if busy { MMUC_FLUSHING } else { 0 }
            }
            MMU_CTL => {
                let stuck = state.faults.stuck;
                let (busy, done) = State::busy(&mut state.clearing, stuck);
                if done {
                    state.tlb.clear();
                }
                state.ctl | if busy { CTL_TLB_CLEARING } else { 0 }
            }
            MMU_PT_PA_BASE => state.pt_base,
            MMU_ADDR_CAP => state.cap,
            MMU_ILLEGAL_ADDR => state.illegal,
            MMU_VIO_ADDR => state.vio_addr,
            MMU_DEBUG_INFO => {
                (state.widths.0 << PA_WIDTH_SHIFT) | (state.widths.1 << VA_WIDTH_SHIFT)
            }
            other => panic!("no MMU register at {other:#x}"),
        }
    }

    fn mmu_write(state: &mut State, offset: usize, value: u32) {
        match offset {
            MMU_PT_PA_BASE | MMU_ADDR_CAP | MMU_ILLEGAL_ADDR => {
                state.log.push(Event::Point(offset));
                match offset {
                    MMU_PT_PA_BASE => state.pt_base = value,
                    MMU_ADDR_CAP => state.cap = value,
                    _ => state.illegal = value,
                }
                if let Some(iova) = state.race.take() {
                    state.traffic = Some(iova);
                }
            }
            MMU_CTL => {
                let sticky = state.ctl & CTL_STICKY & !value;
                state.ctl = sticky | (value & !(CTL_STICKY | CTL_TLB_CLEAR | CTL_TLB_CLEARING));
                if value & CTL_TLB_CLEAR != 0 {
                    state.log.push(Event::Clear);
                    state.clearing = CLEAN_READS;
                }
            }
            MMUC_CONTROL => {
                state.mmuc = value & MMUC_ENABLE;
                if value & MMUC_FLUSH != 0 {
                    state.log.push(Event::Flush);
                    state.flushing = CLEAN_READS;
                }
            }
            other => panic!("no MMU register at {other:#x}"),
        }
    }
}

impl View<'_> {
    /// The model's state for one register access, the GPU's traffic walking
    /// as it is made.
    fn access(&self, what: &str) -> MutexGuard<'_, State> {
        let mut state = self.model.state();
        assert_ne!(
            state.phase,
            Phase::Held,
            "a register was {what} while the GPU was held"
        );
        let traffic = state.traffic;
        if let Some(iova) = traffic {
            let _ = self.model.walk(&mut state, STREAM, iova, false);
        }
        state
    }
}

impl Registers for View<'_> {
    fn read32(&self, offset: usize) -> Result<u32, IommuError> {
        let mut state = self.access("read");
        state.reads += 1;
        Ok(match (self.window, offset) {
            (Window::Mmu, offset) => Self::mmu_read(&mut state, offset),
            (Window::Hub, TFU_CS) => {
                if State::busy_for(&mut state.tfu_busy) {
                    TFU_BUSY
                } else {
                    0
                }
            }
            (Window::Core, GMP_STATUS) => state.gmp_status(),
            (window, other) => panic!("the unit read no status at {window:?} {other:#x}"),
        })
    }

    fn write32(&self, offset: usize, value: u32) -> Result<(), IommuError> {
        let mut state = self.access("written");
        assert_eq!(
            self.window,
            Window::Mmu,
            "the unit wrote a register the GPU's driver drives"
        );
        Self::mmu_write(&mut state, offset, value);
        Ok(())
    }

    fn read64(&self, _offset: usize) -> Result<u64, IommuError> {
        Err(IommuError::Hardware)
    }

    fn write64(&self, _offset: usize, _value: u64) -> Result<(), IommuError> {
        Err(IommuError::Hardware)
    }

    fn window_len(&self) -> usize {
        usize::try_from(PAGE_LEN).expect("a page")
    }
}

impl TableCoherence for Model<'_> {
    fn write_back(&self, phys: u64, len: usize) -> Result<(), IommuError> {
        let end = phys + u64::try_from(len).expect("a length");
        assert!(
            phys.is_multiple_of(4) && end.is_multiple_of(4),
            "the walker reads whole entries"
        );
        let mut state = self.state();
        if state.refused_write_backs > 0 {
            state.refused_write_backs -= 1;
            return Err(IommuError::Hardware);
        }
        let mut at = phys;
        while at < end {
            let page = at & !(IO_PAGE_SIZE - 1);
            let stop = end.min(page + IO_PAGE_SIZE);
            let [from, to] =
                [at, stop].map(|byte| usize::try_from(byte - page).expect("an offset in a page"));
            let written = state.shadow.entry(page).or_insert_with(|| {
                Box::new(Written {
                    bytes: [0; TABLE_BYTES],
                    entries: [0; PAGE_ENTRIES / 64],
                })
            });
            assert!(
                self.frames.read_bytes(at, &mut written.bytes[from..to]),
                "written back memory the frames hold"
            );
            for index in from / 4..to / 4 {
                written.entries[index / 64] |= 1 << (index % 64);
            }
            at = stop;
        }
        Ok(())
    }
}

impl DeviceReset for Model<'_> {
    fn line(
        &self,
        _provider: &HwNode,
        _reset: u32,
        _power: Option<(&HwNode, u32)>,
    ) -> Option<ResetLine> {
        None
    }

    fn hold(&self, _line: ResetLine) {
        let mut state = self.state();
        state.phase = Phase::Held;
        state.log.push(Event::Hold);
        state.reset();
    }

    fn release(&self, _line: ResetLine) -> Result<(), ResetError> {
        let mut state = self.state();
        if state.faults.unclocked {
            state.phase = Phase::Held;
            return Err(ResetError::NoAnswer);
        }
        state.phase = Phase::Released;
        state.log.push(Event::Release);
        Ok(())
    }

    fn open(&self, _line: ResetLine) -> Result<(), ResetError> {
        let mut state = self.state();
        assert_eq!(state.phase, Phase::Released, "only a released GPU opens");
        state.log.push(Event::Open);
        state.faults.restart?;
        state.phase = Phase::Open;
        Ok(())
    }

    /// Its stop stays requested, so the GPU begins no access, drained or not.
    /// A stop once the GPU reached memory corrupts the GMP's counts until a
    /// reset.
    fn drain(&self, _line: ResetLine) -> Result<(), ResetError> {
        let mut state = self.state();
        assert_ne!(state.phase, Phase::Held, "a held GPU has nothing to drain");
        state.log.push(Event::Drain);
        state.phase = Phase::Released;
        if state.worked || state.counting() {
            state.gmp = Gmp::Corrupted;
        }
        if state.faults.stalled {
            Err(ResetError::Undrained)
        } else {
            Ok(())
        }
    }
}

impl TranslationProbe for Model<'_> {
    fn access(&self, stream: u32, iova: u64, write: bool) -> Option<u64> {
        let mut state = self.state();
        self.walk(&mut state, stream, iova, write)
    }

    fn translated(&self, _stream: u32, _address: u64, _write: bool) -> Option<u64> {
        None
    }

    /// The GPU has no ATS.
    fn carries_translated(&self) -> bool {
        false
    }

    fn records_direction(&self) -> bool {
        false
    }
}
