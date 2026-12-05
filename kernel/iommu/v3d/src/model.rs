//! A register-level model of the V3D's MMU, its reset line and the GPU's
//! accesses through it, written from the reading the crate states. Its walker
//! sees table memory only as it was last written back, its TLB caches absent
//! entries too, and it fails any register access while the GPU is held and
//! any repointing while the GPU's memory traffic flows.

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
    ADDR_CAP_ENABLE, CTL_CAP_EXCEEDED, CTL_ENABLE, CTL_PT_INVALID, CTL_STICKY, CTL_TLB_CLEAR,
    CTL_TLB_CLEARING, CTL_WRITE_VIOLATION, ILLEGAL_ADDR_ENABLE, MIB, MMUC_CONTROL, MMUC_ENABLE,
    MMUC_FLUSH, MMUC_FLUSHING, MMU_ADDR_CAP, MMU_CTL, MMU_DEBUG_INFO, MMU_ILLEGAL_ADDR,
    MMU_PT_PA_BASE, MMU_VIO_ADDR, PA_WIDTH_SHIFT, STREAM, VA_WIDTH_SHIFT, WINDOW_LEN,
};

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
    Point,
}

/// How the memory bridge answers a restart.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Restart {
    Answers,
    /// It never restarts, and stops again.
    Refused,
    /// It never restarts, nor stops again.
    RefusedUndrained,
}

pub(crate) struct State {
    pub(crate) phase: Phase,
    pub(crate) clocked: bool,
    pub(crate) stalled: bool,
    pub(crate) restart: Restart,
    pub(crate) stuck: bool,
    /// `MMU_DEBUG_INFO`'s physical and device width fields.
    pub(crate) widths: (u32, u32),
    pub(crate) log: Vec<Event>,
    /// The pages refused accesses were sent to.
    pub(crate) redirected: Vec<u64>,
    pt_base: u32,
    cap: u32,
    illegal: u32,
    ctl: u32,
    mmuc: u32,
    vio_addr: u32,
    tlb: HashMap<u64, u32>,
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
        self.pt_base = 0;
        self.cap = 0;
        self.illegal = 0;
        self.ctl = 0;
        self.mmuc = 0;
        self.vio_addr = 0;
        self.tlb.clear();
    }

    fn refuse(&mut self, iova: u64, kind: u32) -> Option<u64> {
        self.ctl |= kind;
        let shift = (self.widths.1 + crate::WIDTH_BASE).saturating_sub(crate::INPUT_BITS);
        self.vio_addr = u32::try_from(iova >> shift).expect("an address the MMU holds");
        if self.illegal & ILLEGAL_ADDR_ENABLE != 0 {
            self.redirected
                .push(u64::from(self.illegal & !ILLEGAL_ADDR_ENABLE) * IO_PAGE_SIZE);
        }
        None
    }

    /// The entry the walker reads at `address`, if it was ever written back.
    fn walked(&self, address: u64) -> Option<u32> {
        let page = address & !(IO_PAGE_SIZE - 1);
        let index = usize::try_from(address - page).expect("an offset in a page") / 4;
        self.shadow.get(&page)?.entry(index)
    }
}

pub(crate) struct Model<'f> {
    frames: &'f HostFrames,
    state: Mutex<State>,
}

impl<'f> Model<'f> {
    /// A GPU held in reset with its clock running, over `frames`.
    pub(crate) fn new(frames: &'f HostFrames) -> Self {
        Self {
            frames,
            state: Mutex::new(State {
                phase: Phase::Held,
                clocked: true,
                stalled: false,
                restart: Restart::Answers,
                stuck: false,
                widths: (2, 2),
                log: Vec::new(),
                redirected: Vec::new(),
                pt_base: 0,
                cap: 0,
                illegal: 0,
                ctl: 0,
                mmuc: 0,
                vio_addr: 0,
                tlb: HashMap::new(),
                shadow: HashMap::new(),
            }),
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("model lock")
    }

    pub(crate) const fn frames(&self) -> &'f HostFrames {
        self.frames
    }

    /// The 32-bit entry the walker sees at `address`.
    pub(crate) fn seen(&self, address: u64) -> Option<u32> {
        self.state().walked(address)
    }
}

impl Registers for &Model<'_> {
    fn read32(&self, offset: usize) -> Result<u32, IommuError> {
        let state = self.state();
        assert_ne!(
            state.phase,
            Phase::Held,
            "a register was read while the GPU was held"
        );
        Ok(match offset {
            MMUC_CONTROL => state.mmuc | if state.stuck { MMUC_FLUSHING } else { 0 },
            MMU_CTL => state.ctl | if state.stuck { CTL_TLB_CLEARING } else { 0 },
            MMU_PT_PA_BASE => state.pt_base,
            MMU_ADDR_CAP => state.cap,
            MMU_ILLEGAL_ADDR => state.illegal,
            MMU_VIO_ADDR => state.vio_addr,
            MMU_DEBUG_INFO => {
                (state.widths.0 << PA_WIDTH_SHIFT) | (state.widths.1 << VA_WIDTH_SHIFT)
            }
            other => panic!("no MMU register at {other:#x}"),
        })
    }

    fn write32(&self, offset: usize, value: u32) -> Result<(), IommuError> {
        let mut state = self.state();
        assert_ne!(
            state.phase,
            Phase::Held,
            "a register was written while the GPU was held"
        );
        match offset {
            MMU_PT_PA_BASE | MMU_ADDR_CAP | MMU_ILLEGAL_ADDR => {
                assert_ne!(
                    state.phase,
                    Phase::Open,
                    "the MMU was repointed under live traffic"
                );
                state.log.push(Event::Point);
                match offset {
                    MMU_PT_PA_BASE => state.pt_base = value,
                    MMU_ADDR_CAP => state.cap = value,
                    _ => state.illegal = value,
                }
            }
            MMU_CTL => {
                let sticky = state.ctl & CTL_STICKY & !value;
                state.ctl = sticky | (value & !(CTL_STICKY | CTL_TLB_CLEAR | CTL_TLB_CLEARING));
                if value & CTL_TLB_CLEAR != 0 && !state.stuck {
                    state.tlb.clear();
                }
            }
            MMUC_CONTROL => {
                state.mmuc = value & MMUC_ENABLE;
                if value & MMUC_FLUSH != 0 && !state.stuck {
                    state.tlb.clear();
                }
            }
            other => panic!("no MMU register at {other:#x}"),
        }
        Ok(())
    }

    fn read64(&self, _offset: usize) -> Result<u64, IommuError> {
        Err(IommuError::Hardware)
    }

    fn write64(&self, _offset: usize, _value: u64) -> Result<(), IommuError> {
        Err(IommuError::Hardware)
    }

    fn window_len(&self) -> usize {
        usize::try_from(WINDOW_LEN).expect("a page")
    }
}

impl TableCoherence for Model<'_> {
    fn write_back(&self, phys: u64, len: usize) {
        let end = phys + u64::try_from(len).expect("a length");
        assert!(
            phys.is_multiple_of(4) && end.is_multiple_of(4),
            "the walker reads whole entries"
        );
        let mut state = self.state();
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
        if !state.clocked {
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
        match state.restart {
            Restart::Answers => {
                state.phase = Phase::Open;
                Ok(())
            }
            Restart::Refused => Err(ResetError::NoAnswer),
            Restart::RefusedUndrained => Err(ResetError::Undrained),
        }
    }

    /// Its stop stays requested, so the GPU begins no access, drained or not.
    fn drain(&self, _line: ResetLine) -> Result<(), ResetError> {
        let mut state = self.state();
        assert_ne!(state.phase, Phase::Held, "a held GPU has nothing to drain");
        state.log.push(Event::Drain);
        state.phase = Phase::Released;
        if state.stalled {
            Err(ResetError::Undrained)
        } else {
            Ok(())
        }
    }
}

impl TranslationProbe for Model<'_> {
    fn access(&self, stream: u32, iova: u64, write: bool) -> Option<u64> {
        let mut state = self.state();
        if stream != STREAM || state.phase != Phase::Open {
            return None;
        }
        if state.ctl & CTL_ENABLE == 0 {
            return Some(iova);
        }
        if state.cap & ADDR_CAP_ENABLE != 0 && iova >= u64::from(state.cap & 0xfff) * MIB {
            return state.refuse(iova, CTL_CAP_EXCEEDED);
        }
        let page = iova / IO_PAGE_SIZE;
        let entry = if let Some(&cached) = state.tlb.get(&page) {
            cached
        } else {
            let at = u64::from(state.pt_base) * IO_PAGE_SIZE + page * 4;
            let walked = state
                .walked(at)
                .expect("the walker read table memory never written back");
            state.tlb.insert(page, walked);
            walked
        };
        if entry & VALID == 0 {
            return state.refuse(iova, CTL_PT_INVALID);
        }
        if write && entry & WRITABLE == 0 {
            return state.refuse(iova, CTL_WRITE_VIOLATION);
        }
        Some(u64::from(entry & FRAME) * IO_PAGE_SIZE + iova % IO_PAGE_SIZE)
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
