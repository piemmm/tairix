use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use tairix_riscos_arm::bus::{Abort, Bus, Width};

use super::layout::{APPLICATION, HIGH_ZERO_PAGE, RISC_OS_5, SHARED};
use super::*;

const MIB: u64 = 1024 * 1024;

/// A call the address space made of the rest of the kernel.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Call {
    PreGrow { bytes: u32, size: u32, block: usize },
    PostGrow { bytes: u32, size: u32, block: usize },
    PreShrink { bytes: u32, size: u32 },
    PostShrink { bytes: u32, size: u32 },
    TestShrink { size: u32 },
    ResizePmp { pages: i32, area: i32 },
    Moved { bytes: i32, area: i32 },
    Memory { change: i32 },
    Created(u32),
    Removed(u32),
    Renumbered(u32, u32),
    Unsafe(usize),
    Safe(usize, usize),
    Fiq(bool),
    MovingMemory(u32),
}

/// How a grow handler refuses.
#[derive(Clone, Copy)]
pub(super) enum Refused {
    /// Naming no error.
    Silently,
}

/// A kernel that records every call and answers as its fields say.
#[derive(Default)]
#[expect(clippy::struct_excessive_bools, reason = "each a switch a test sets")]
pub(super) struct Recorder {
    pub calls: Vec<Call>,
    /// Whether every grow handler refuses.
    pub refuse_grow: Option<Refused>,
    /// The pages a grow handler names, from the first entry on.
    pub name_pages: Vec<u32>,
    /// Whether a grow handler answers "RESV", taking reserved pages.
    pub take_reserved: bool,
    /// The most a shrink handler allows.
    pub allow_shrink: Option<u32>,
    pub test_shrink: u32,
    pub claim_service: bool,
    pub claim_upcall: bool,
    /// The current active object; zero places it below application space.
    pub active: u32,
    pub interrupt: bool,
    /// Grows granted before every later one is refused.
    pub refuse_after: Option<usize>,
    /// A change a shrink handler makes from inside itself.
    pub regrow: Option<(i32, i32)>,
    /// An area a grow handler tries to remove from inside itself, and what
    /// each try answered.
    pub remove_inside: Option<u32>,
    pub nested: Vec<Result<(), AreaError>>,
    /// A sparse claim, area, base and size, a shrink handler makes from
    /// inside itself.
    pub claim_inside: Option<(u32, u32, u32)>,
    /// An area a shrink handler removes, making a pool in its place.
    pub replace_inside: Option<u32>,
    /// The pool it made.
    pub replacement: Option<u32>,
    /// Whether each shrink test and each `Service_MemoryMoved` makes
    /// another shrinkable area.
    pub breed: bool,
    /// Each `Service_PagesUnsafe` block.
    pub announced: Vec<Vec<PageEntry>>,
    /// Each `Service_PagesSafe` pair of blocks.
    pub swapped: Vec<(Vec<PageEntry>, Vec<PageEntry>)>,
}

/// A shrinkable area of a page, for a guest to make from inside a handler.
const CHILD: Create<'static> = Create {
    number: None,
    size: 0x1000,
    base: None,
    flags: AreaFlags::SHRINKABLE,
    max: Some(0x1000),
    handler: Some(0x03F0_0000),
    workspace: None,
    title: Some(b"Child"),
    pool: 0,
    caller: Bits::Bit32,
};

/// A pool of four slots and no window, for a guest to make from inside a
/// handler.
const POOL: Create<'static> = Create {
    number: None,
    size: 0,
    base: None,
    flags: AreaFlags::PMP | AreaFlags::NEEDS_SPECIFIC_PAGES,
    max: Some(0),
    handler: Some(0x03F0_0000),
    workspace: None,
    title: Some(b"Pool"),
    pool: 4,
    caller: Bits::Bit32,
};

impl Recorder {
    pub fn new() -> Self {
        Self {
            active: u32::MAX,
            claim_upcall: true,
            ..Self::default()
        }
    }

    pub fn take(&mut self) -> Vec<Call> {
        core::mem::take(&mut self.calls)
    }
}

impl Guest for Recorder {
    fn pre_grow(
        &mut self,
        memory: &mut Memory,
        _: Handler,
        block: &mut [PageEntry],
        bytes: u32,
        size: u32,
    ) -> Result<Allowed, Option<GuestError>> {
        self.calls.push(Call::PreGrow {
            bytes,
            size,
            block: block.len(),
        });
        if let Some(Refused::Silently) = self.refuse_grow {
            return Err(None);
        }
        let grows = self
            .calls
            .iter()
            .filter(|call| matches!(call, Call::PreGrow { .. }))
            .count();
        if self.refuse_after.is_some_and(|granted| grows > granted) {
            return Err(None);
        }
        if let Some(area) = self.remove_inside {
            let answer = memory.remove_area(area, &mut Self::new());
            self.nested.push(answer);
        }
        for (entry, &page) in block.iter_mut().zip(&self.name_pages) {
            entry.page = Some(page);
        }
        Ok(Allowed {
            reserved: self.take_reserved,
        })
    }

    fn post_grow(
        &mut self,
        _: &mut Memory,
        _: Handler,
        block: &[PageEntry],
        bytes: u32,
        size: u32,
    ) {
        self.calls.push(Call::PostGrow {
            bytes,
            size,
            block: block.len(),
        });
    }

    fn pre_shrink(
        &mut self,
        _: &mut Memory,
        _: Handler,
        bytes: u32,
        size: u32,
    ) -> Result<u32, Option<GuestError>> {
        self.calls.push(Call::PreShrink { bytes, size });
        Ok(self.allow_shrink.map_or(bytes, |most| bytes.min(most)))
    }

    fn post_shrink(&mut self, memory: &mut Memory, _: Handler, bytes: u32, size: u32) {
        self.calls.push(Call::PostShrink { bytes, size });
        if let Some((area, bytes)) = self.regrow.take() {
            let _ = memory.change_area(area, bytes, &mut Self::new());
        }
        if let Some((area, base, size)) = self.claim_inside.take() {
            let _ = memory.sparse_claim(area, base, size, &mut Self::new());
        }
        if let Some(area) = self.replace_inside.take() {
            let _ = memory.remove_area(area, &mut Self::new());
            self.replacement = memory
                .create_area(&POOL, &mut Self::new())
                .ok()
                .map(|made| made.number);
        }
    }

    fn test_shrink(&mut self, memory: &mut Memory, _: Handler, size: u32) -> u32 {
        self.calls.push(Call::TestShrink { size });
        if self.breed {
            let _ = memory.create_area(&CHILD, &mut Self::new());
        }
        self.test_shrink
    }

    fn resize_pmp(
        &mut self,
        _: &mut Memory,
        _: Handler,
        pages: i32,
        area: i32,
    ) -> Result<(), Option<GuestError>> {
        self.calls.push(Call::ResizePmp { pages, area });
        Ok(())
    }

    fn service(&mut self, memory: &mut Memory, service: Service<'_>) -> bool {
        match service {
            Service::PagesUnsafe { pages } => self.announced.push(pages.to_vec()),
            Service::PagesSafe { old, new } => self.swapped.push((old.to_vec(), new.to_vec())),
            Service::MemoryMoved { .. } if self.breed => {
                let _ = memory.create_area(&CHILD, &mut Self::new());
            }
            _ => {}
        }
        self.calls.push(match service {
            Service::Memory { change, .. } => Call::Memory { change },
            Service::MemoryMoved { bytes, area } => Call::Moved { bytes, area },
            Service::DynamicAreaCreate { area } => Call::Created(area),
            Service::DynamicAreaRemove { area } => Call::Removed(area),
            Service::DynamicAreaRenumber { old, new } => Call::Renumbered(old, new),
            Service::PagesUnsafe { pages } => Call::Unsafe(pages.len()),
            Service::PagesSafe { old, new } => Call::Safe(old.len(), new.len()),
            Service::ClaimFiq => Call::Fiq(true),
            Service::ReleaseFiq => Call::Fiq(false),
        });
        matches!(service, Service::Memory { .. }) && self.claim_service
    }

    fn moving_memory(&mut self, _: &mut Memory, bytes: u32) -> bool {
        self.calls.push(Call::MovingMemory(bytes));
        self.claim_upcall
    }

    fn active_object(&self) -> u32 {
        self.active
    }

    fn in_interrupt(&self) -> bool {
        self.interrupt
    }
}

/// A shared session with 64 MiB of RAM.
pub(super) fn shared() -> Memory {
    Memory::new(&SHARED, Ceiling::derive(256 * MIB)).unwrap()
}

fn read(memory: &mut Memory, address: u32, privileged: bool) -> Result<u32, Abort> {
    memory.bus().read(address, Width::Word, privileged)
}

#[test]
fn every_session_has_zero_page_scratch_space_and_its_stacks() {
    let mut memory = shared();
    let used = memory.pages_in_use();
    assert_eq!(
        used,
        4 + 4 + 1 + 14,
        "zero page, scratch, the compatibility page, 56 KiB of stacks"
    );
    assert_eq!(memory.free_pages(), 64 * 256 - used, "a quarter of 256 MiB");
    memory
        .bus()
        .write(HIGH_ZERO_PAGE + 0x10C, Width::Word, 7, true)
        .unwrap();
    assert_eq!(
        read(&mut memory, HIGH_ZERO_PAGE + 0x10C, false),
        Ok(7),
        "User mode reads it"
    );
    assert_eq!(
        memory.bus().write(HIGH_ZERO_PAGE, Width::Word, 0, false),
        Err(Abort::Permission)
    );
    let svc = SHARED.stacks.supervisor.clone();
    memory
        .bus()
        .write(svc.end - 4, Width::Word, 1, true)
        .unwrap();
    assert_eq!(
        read(&mut memory, svc.end - 4, false),
        Err(Abort::Permission),
        "a stack is privileged"
    );
    assert_eq!(
        read(&mut memory, svc.start - 4, true),
        Err(Abort::Translation),
        "a guard below each stack"
    );
}

#[test]
fn a_task_sees_the_low_pages_its_profile_has() {
    let mut memory = shared();
    let old = memory.create_slot(Bits::Bit26).unwrap();
    let new = memory.create_slot(Bits::Bit32).unwrap();
    memory
        .bus()
        .write(HIGH_ZERO_PAGE + 0x104, Width::Byte, 0x5A, true)
        .unwrap();
    memory.switch_slot(old).unwrap();
    assert_eq!(
        read(&mut memory, 0x104, false),
        Ok(0x5A),
        "zero page at zero, one frame with &FFFF0000's"
    );
    memory
        .bus()
        .write(0x4000, Width::Word, 0x1234, true)
        .unwrap();
    memory.switch_slot(new).unwrap();
    assert_eq!(
        read(&mut memory, 0x20, false),
        Ok(u32::from_le_bytes(*b"A pr")),
        "the compatibility page's warning"
    );
    assert_eq!(read(&mut memory, 0x104, false), Ok(0), "a quiet variable");
    assert_eq!(
        memory.bus().write(0, Width::Word, 0, true),
        Err(Abort::Permission)
    );
    assert_eq!(
        memory.bus().fetch(0, true).map(|_| ()),
        Err(Abort::Permission),
        "nor run"
    );
    assert_eq!(
        read(&mut memory, 0x1000, true),
        Err(Abort::Translation),
        "the rest of it aborts"
    );
    assert_eq!(
        read(&mut memory, 0x4000, false),
        Ok(0x1234),
        "one ScratchSpace for both"
    );
}

#[test]
fn user_mode_writes_the_low_pages_only_as_a_26bit_task_sees_them() {
    let mut memory = shared();
    let old = memory.create_slot(Bits::Bit26).unwrap();
    let new = memory.create_slot(Bits::Bit32).unwrap();
    memory.switch_slot(old).unwrap();
    memory
        .bus()
        .write(0x9B2, Width::Byte, 3, false)
        .expect("zero page");
    memory
        .bus()
        .write(0x4000, Width::Word, 0x1234, false)
        .expect("ScratchSpace");
    assert_eq!(
        read(&mut memory, HIGH_ZERO_PAGE + 0x9B0, true),
        Ok(3 << 16),
        "into zero page's own frame"
    );
    assert_eq!(
        memory
            .bus()
            .write(HIGH_ZERO_PAGE + 0x9B2, Width::Byte, 3, false),
        Err(Abort::Permission),
        "not through &FFFF0000"
    );
    memory.switch_slot(new).unwrap();
    assert_eq!(read(&mut memory, 0x4000, false), Ok(0x1234));
    assert_eq!(
        memory.bus().write(0x4000, Width::Word, 0, false),
        Err(Abort::Permission),
        "a 32-bit task's User mode reads ScratchSpace"
    );
}

#[test]
fn the_compatibility_page_comes_and_goes_for_every_32bit_task_at_once() {
    let mut memory = shared();
    let old = memory.create_slot(Bits::Bit26).unwrap();
    let first = memory.create_slot(Bits::Bit32).unwrap();
    memory.mirror_vectors(&[0xE59F_F3F8; 8]);
    memory.switch_slot(first).unwrap();
    assert_eq!(read(&mut memory, 0, false), Ok(0xE59F_F3F8), "a vector");
    memory.set_compatibility_page(false).unwrap();
    assert!(!memory.compatibility_page());
    assert_eq!(read(&mut memory, 0, false), Err(Abort::Translation));
    let second = memory.create_slot(Bits::Bit32).unwrap();
    memory.switch_slot(second).unwrap();
    assert_eq!(
        read(&mut memory, 0, false),
        Err(Abort::Translation),
        "a task made while it is hidden has none"
    );
    memory.switch_slot(old).unwrap();
    assert_eq!(read(&mut memory, 0, true), Ok(0), "26-bit zero page stays");
    memory.set_compatibility_page(true).unwrap();
    memory.set_compatibility_page(true).unwrap();
    for slot in [first, second] {
        memory.switch_slot(slot).unwrap();
        assert_eq!(read(&mut memory, 0, false), Ok(0xE59F_F3F8));
    }
}

#[test]
fn host_code_is_read_only_and_runs_as_host_code() {
    let mut memory = shared();
    let code = vec![0xE7F0_00F0, 0xE12F_FF1E];
    let address = memory.install_host(&code).unwrap();
    assert_eq!(address, SHARED.host.start);
    let fetch = memory.bus().fetch(address, false).unwrap();
    assert!(fetch.host);
    assert_eq!(fetch.word, 0xE7F0_00F0);
    assert_eq!(
        memory.bus().write(address, Width::Word, 0, true),
        Err(Abort::Permission)
    );
    let next = memory.install_host(&vec![0; 2000]).unwrap();
    assert_eq!(next, address + 0x1000, "each install takes whole pages");
    assert_eq!(
        memory.install_host(&vec![0; 1 << 20]),
        Err(MemoryError::HostFull)
    );
}

#[test]
fn the_guest_is_shown_its_ceiling_and_held_to_it() {
    let mut memory = Memory::new(&RISC_OS_5, Ceiling::derive(64 * MIB)).unwrap();
    assert_eq!(memory.ram(), 16 * MIB);
    let slot = memory.create_slot(Bits::Bit32).unwrap();
    let free = memory.free_pages();
    memory.set_slot_size(slot, 0x10_0000).unwrap();
    assert_eq!(memory.free_pages(), free - 256);
    assert_eq!(
        memory.set_slot_size(slot, (free + 1) * PAGE_SIZE),
        Err(MemoryError::NoMemory),
        "a page past the ceiling"
    );
    assert_eq!(memory.slot_size(slot), Some(0x10_0000), "all or nothing");
}

#[test]
fn a_slot_grows_and_shrinks_in_its_own_space() {
    let mut memory = shared();
    let a = memory.create_slot(Bits::Bit32).unwrap();
    let b = memory.create_slot(Bits::Bit32).unwrap();
    memory.set_slot_size(a, 0x2001).unwrap();
    assert_eq!(memory.slot_size(a), Some(0x3000), "whole pages");
    memory.switch_slot(a).unwrap();
    memory
        .bus()
        .write(APPLICATION + 0x2FFC, Width::Word, 0xA, false)
        .unwrap();
    memory.switch_slot(b).unwrap();
    assert_eq!(
        read(&mut memory, APPLICATION, false),
        Err(Abort::Translation),
        "b has none"
    );
    memory.set_slot_size(b, 0x1000).unwrap();
    assert_eq!(
        read(&mut memory, APPLICATION, false),
        Ok(0),
        "its own, zeroed"
    );
    memory.switch_slot(a).unwrap();
    assert_eq!(read(&mut memory, APPLICATION + 0x2FFC, false), Ok(0xA));
    memory.set_slot_size(a, 0x1000).unwrap();
    assert_eq!(
        read(&mut memory, APPLICATION + 0x1000, false),
        Err(Abort::Translation)
    );
    let free = memory.free_pages();
    memory.switch_slot(b).unwrap();
    memory.destroy_slot(a).unwrap();
    assert_eq!(memory.free_pages(), free + 1, "its page freed");
    assert_eq!(memory.slot_size(a), None, "the handle names nothing now");
    assert_eq!(
        memory.destroy_slot(b),
        Err(MemoryError::Slot),
        "the current one"
    );
}

/// A context's slot is made before its program is known, so the program it
/// starts makes it its own: the low pages its profile has, counted as 26-bit
/// code while it is, and refused where a 26-bit slot could not be one.
#[test]
fn a_slot_takes_the_profile_of_the_program_it_starts() {
    let mut memory = shared();
    let slot = memory.create_slot(Bits::Bit32).unwrap();
    memory.switch_slot(slot).unwrap();
    memory
        .bus()
        .write(HIGH_ZERO_PAGE + 0x104, Width::Byte, 0x5A, true)
        .unwrap();
    assert_ne!(
        read(&mut memory, 0x104, false),
        Ok(0x5A),
        "the page at zero"
    );
    assert!(!memory.resident_26bit());

    assert_eq!(memory.set_slot_bits(slot, Bits::Bit26), Ok(()));
    assert_eq!(memory.slot_bits(slot), Some(Bits::Bit26));
    assert_eq!(
        read(&mut memory, 0x104, false),
        Ok(0x5A),
        "zero page at zero"
    );
    assert!(memory.resident_26bit());
    assert_eq!(memory.set_slot_bits(slot, Bits::Bit26), Ok(()), "already");

    assert_eq!(memory.set_slot_bits(slot, Bits::Bit32), Ok(()));
    assert_ne!(read(&mut memory, 0x104, false), Ok(0x5A));
    assert!(!memory.resident_26bit(), "counted once each way");

    memory
        .set_slot_size(slot, SHARED.top_26bit + 0x1000 - APPLICATION)
        .unwrap();
    assert_eq!(
        memory.set_slot_bits(slot, Bits::Bit26),
        Err(MemoryError::Not26Bit),
        "past a 26-bit slot's top"
    );
    assert_eq!(memory.slot_bits(slot), Some(Bits::Bit32), "as it was");
    let mut five = Memory::new(&RISC_OS_5, Ceiling::derive(64 * MIB)).unwrap();
    let only = five.create_slot(Bits::Bit32).unwrap();
    assert_eq!(
        five.set_slot_bits(only, Bits::Bit26),
        Err(MemoryError::Not26Bit)
    );
}

#[test]
fn a_26bit_slot_stops_at_28_mib_and_the_32bit_only_layout_refuses_one() {
    let mut memory = Memory::new(&SHARED, Ceiling::derive(1024 * MIB)).unwrap();
    let old = memory.create_slot(Bits::Bit26).unwrap();
    assert_eq!(memory.set_slot_size(old, 0x01C0_0000 - APPLICATION), Ok(()));
    assert_eq!(
        memory.set_slot_size(old, 0x01C0_1000 - APPLICATION),
        Err(MemoryError::TooLarge)
    );
    let mut five = Memory::new(&RISC_OS_5, Ceiling::derive(64 * MIB)).unwrap();
    assert_eq!(five.create_slot(Bits::Bit26), Err(MemoryError::Not26Bit));
}

#[test]
fn a_32bit_slot_takes_the_window_only_while_no_26bit_code_is_resident() {
    let mut memory = Memory::new(&SHARED, Ceiling::derive(1024 * MIB)).unwrap();
    let new = memory.create_slot(Bits::Bit32).unwrap();
    let into_window = 0x0200_0000 - APPLICATION;
    assert_eq!(
        memory.set_slot_size(new, into_window),
        Ok(()),
        "no 26-bit code yet"
    );
    assert_eq!(
        memory.set_slot_size(new, SHARED.top_32bit + 0x1000 - APPLICATION),
        Err(MemoryError::TooLarge),
        "never past the RMA"
    );
    memory.set_slot_size(new, 0).unwrap();
    memory.note_module_26bit(true);
    assert_eq!(
        memory.set_slot_size(new, into_window),
        Err(MemoryError::Window),
        "a 26-bit module is resident, and the session window says why"
    );
    assert_eq!(memory.slot_limit(new), Some(SHARED.top_26bit - APPLICATION));
    memory.note_module_26bit(false);
    let old = memory.create_slot(Bits::Bit26).unwrap();
    assert_eq!(
        memory.set_slot_size(new, into_window),
        Err(MemoryError::Window),
        "a 26-bit task too"
    );
    memory.switch_slot(new).unwrap();
    memory.destroy_slot(old).unwrap();
    assert_eq!(memory.set_slot_size(new, into_window), Ok(()));
}

#[test]
fn the_application_limit_moves_only_over_nothing() {
    let mut memory = Memory::new(&RISC_OS_5, Ceiling::derive(1024 * MIB)).unwrap();
    let slot = memory.create_slot(Bits::Bit32).unwrap();
    memory.set_slot_size(slot, 0x10_0000).unwrap();
    assert_eq!(
        memory.set_application_limit(0),
        Ok(0x2000_0000),
        "zero reads it"
    );
    assert_eq!(
        memory.set_application_limit(0x0800_0001),
        Err(AreaError::BadParameters)
    );
    assert_eq!(
        memory.set_application_limit(0x2000_1000),
        Err(AreaError::BadParameters)
    );
    assert_eq!(
        memory.set_application_limit(0x8000),
        Err(AreaError::BadParameters)
    );
    assert_eq!(
        memory.set_application_limit(0x8000 + 0x8_0000),
        Err(AreaError::OverlappingAreas),
        "below a slot's top"
    );
    assert_eq!(memory.set_application_limit(0x0800_0000), Ok(0x2000_0000));
    assert_eq!(
        memory.set_slot_size(slot, 0x0800_0000),
        Err(MemoryError::TooLarge)
    );
    assert_eq!(memory.slot_limit(slot), Some(0x0800_0000 - APPLICATION));
}

#[test]
fn a_range_grants_rights_exactly_where_its_report_has_them_all() {
    use super::check::{PRIVILEGED_READ, PRIVILEGED_WRITE, USER_WRITE};
    let mut memory = shared();
    let slot = memory.create_slot(Bits::Bit32).unwrap();
    memory.set_slot_size(slot, 0x1_0000).unwrap();
    memory.switch_slot(slot).unwrap();
    let top = u64::from(APPLICATION) + 0x1_0000;
    let ranges = [
        (APPLICATION, top),
        (APPLICATION, top + 1),
        (APPLICATION + 0xFFFF, u64::from(APPLICATION) + 0xFFFF),
        (APPLICATION, 1 << 32),
        (APPLICATION, u64::MAX),
        (u32::MAX, 1 << 32),
        (0, 0x100),
        (SHARED.host.start, u64::from(SHARED.host.start) + 8),
    ];
    for (start, end) in ranges {
        for rights in [
            PRIVILEGED_READ,
            PRIVILEGED_READ | PRIVILEGED_WRITE,
            USER_WRITE,
        ] {
            let reported = memory.check_access(start, end) & rights == rights;
            assert_eq!(
                memory.grants(start, end, rights),
                reported,
                "{start:#X}..{end:#X} rights {rights:#X}"
            );
        }
    }
}

#[test]
fn leaving_every_slot_maps_no_application_space_until_one_is_switched_to() {
    let mut memory = shared();
    let slot = memory.create_slot(Bits::Bit32).unwrap();
    memory.set_slot_size(slot, 0x1000).unwrap();
    memory.switch_slot(slot).unwrap();
    memory
        .bus()
        .write(APPLICATION, Width::Word, 0xA, false)
        .unwrap();
    memory.leave_slot().unwrap();
    assert_eq!(memory.current_slot(), None);
    assert_eq!(
        read(&mut memory, APPLICATION, false),
        Err(Abort::Translation)
    );
    memory.switch_slot(slot).unwrap();
    assert_eq!(read(&mut memory, APPLICATION, false), Ok(0xA));
    memory.leave_slot().unwrap();
    memory.destroy_slot(slot).unwrap();
}

/// The kernel's own code runs with no slot current as a session starts and
/// between contexts, and takes exceptions then: a 26-bit kernel's processor
/// reads its vectors at zero, which are the zero page's.
#[test]
fn the_low_pages_are_the_kernel_s_own_while_no_slot_is_current() {
    let mut memory = shared();
    let in_none = |memory: &mut Memory| {
        memory
            .bus()
            .write(HIGH_ZERO_PAGE + 0x18, Width::Word, 0xE59F_F3F8, true)
            .unwrap();
        assert_eq!(read(memory, 0x18, true), Ok(0xE59F_F3F8), "the vectors");
        assert!(memory.bus().fetch(0x18, true).is_ok(), "to be run");
        memory
            .bus()
            .write(0x4000, Width::Word, 0x1234, true)
            .unwrap();
        assert_eq!(read(memory, 0x4000, true), Ok(0x1234), "ScratchSpace");
        assert_eq!(read(memory, APPLICATION, true), Err(Abort::Translation));
    };
    in_none(&mut memory);
    let slot = memory.create_slot(Bits::Bit32).unwrap();
    memory.switch_slot(slot).unwrap();
    memory.leave_slot().unwrap();
    in_none(&mut memory);
}

#[test]
fn a_32bit_kernel_s_code_sees_the_compatibility_page_as_its_tasks_do_with_no_slot_current() {
    let mut memory = Memory::new(&RISC_OS_5, Ceiling::derive(256 * MIB)).unwrap();
    memory.mirror_vectors(&[0xE59F_F3F8; 8]);
    assert_eq!(read(&mut memory, 0, false), Ok(0xE59F_F3F8));
    assert_eq!(
        memory.bus().write(0, Width::Word, 0, true),
        Err(Abort::Permission)
    );
    memory.set_compatibility_page(false).unwrap();
    assert_eq!(read(&mut memory, 0, false), Err(Abort::Translation));
    memory.set_compatibility_page(true).unwrap();
    assert_eq!(read(&mut memory, 0, false), Ok(0xE59F_F3F8));

    let mut shared = shared();
    shared.set_compatibility_page(false).unwrap();
    assert!(
        read(&mut shared, 0, true).is_ok(),
        "a 26-bit kernel's zero page is none of it"
    );
}

/// A device that answers nothing it is asked.
struct Inert;

impl tairix_riscos_arm::mmu::Device for Inert {
    fn read(&mut self, _: u32, _: Width, _: bool, refused: Abort) -> Result<u32, Abort> {
        Err(refused)
    }

    fn write(&mut self, _: u32, _: Width, _: u32, _: bool, refused: Abort) -> Result<(), Abort> {
        Err(refused)
    }
}

#[test]
fn chips_given_no_addresses_are_refused_as_such() {
    let mut memory = shared();
    assert_eq!(
        memory.attach_chips(Box::new(Inert), 0x0300_0000..0x0300_0000, &[]),
        Err(MemoryError::EmptyRange)
    );
    assert_eq!(
        memory.attach_chips(Box::new(Inert), 0x0300_0000..0x0300_1000, &[]),
        Ok(())
    );
}
