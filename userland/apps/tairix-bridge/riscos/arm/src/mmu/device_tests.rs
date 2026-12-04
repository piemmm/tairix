//! The device, the guards, the physical window and the zones, and the
//! processor stopping at what the memory system does not model.

use alloc::boxed::Box;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;

use super::*;
use crate::bus::{Watch, Watching};
use crate::cpu::{Cpu, Stop, Unmodelled};
use crate::instruction::Set;
use crate::profile::BIT26;
use crate::psr::Mode;
use crate::reg::Reg;

const RW: Access = Access {
    user: Rights::ReadWrite,
    privileged: Rights::ReadWrite,
    execute: true,
};
const READ_ONLY: Access = Access {
    user: Rights::Read,
    privileged: Rights::Read,
    execute: true,
};
const PRIVILEGED: Access = Access {
    user: Rights::None,
    privileged: Rights::ReadWrite,
    execute: true,
};
const DISPLAY: Watcher = match Watcher::new(0) {
    Some(watcher) => watcher,
    None => panic!(),
};
/// The device's ranges.
const CHIPS: Range<u32> = 0x0300_0000..0x0400_0000;
/// The one word it does not model.
const UNMODELLED: u32 = 0x03FF_FFFC;

/// Hardware that answers a privileged read with its address marked, takes
/// privileged writes, leaves User mode's accesses to the tables, does not
/// model a write to [`UNMODELLED`] and holds no code.
#[derive(Default)]
struct Chips {
    written: Vec<(u32, Width, u32)>,
}

impl Device for Chips {
    fn read(
        &mut self,
        address: u32,
        _width: Width,
        privileged: bool,
        refused: Abort,
    ) -> Result<u32, Abort> {
        if privileged {
            Ok(address ^ 0xA5A5_0000)
        } else {
            Err(refused)
        }
    }

    fn write(
        &mut self,
        address: u32,
        width: Width,
        value: u32,
        privileged: bool,
        refused: Abort,
    ) -> Result<(), Abort> {
        if !privileged {
            return Err(refused);
        }
        if address == UNMODELLED {
            return Err(Abort::Unmodelled);
        }
        self.written.push((address, width, value));
        Ok(())
    }

    fn fetch(&mut self, _address: u32, privileged: bool, refused: Abort) -> Abort {
        if privileged {
            Abort::Unmodelled
        } else {
            refused
        }
    }
}

fn chips(mmu: &Mmu) -> &Chips {
    let device: &dyn Any = mmu.device().expect("attached");
    device.downcast_ref().expect("the chips")
}

/// An MMU with a frame mapped at `address` with `access`, the chips
/// attached over [`CHIPS`].
fn with_chips(address: u32, access: Access) -> (Mmu, Frame) {
    let mut mmu = Mmu::new(16).unwrap();
    let frame = mmu.allocate(FrameKind::Memory).unwrap();
    mmu.map(Table::Global, address, frame, access).unwrap();
    mmu.release(frame).unwrap();
    mmu.attach(Box::new(Chips::default()), CHIPS).unwrap();
    (mmu, frame)
}

#[test]
fn a_device_answers_in_its_ranges_what_the_tables_do_not_grant() {
    let (mut mmu, _) = with_chips(0x0300_1000, RW);
    mmu.write(0x0300_1000, Width::Word, 7, true).unwrap();
    assert_eq!(
        mmu.read(0x0300_1000, Width::Word, false),
        Ok(7),
        "a page the tables map is memory"
    );
    assert_eq!(mmu.read(0x0340_0000, Width::Word, true), Ok(0xA6E5_0000));
    assert_eq!(
        mmu.read(0x0340_0001, Width::Byte, true),
        Ok(0x01),
        "held to its width"
    );
    mmu.write(0x0340_0000, Width::Word, 0x1234, true).unwrap();
    mmu.write(0x0340_0002, Width::Half, 0xFFFF_ABCD, true)
        .unwrap();
    assert_eq!(
        mmu.read(0x0340_0000, Width::Word, false),
        Err(Abort::Translation),
        "User mode's left to the tables"
    );
    assert_eq!(
        mmu.write(UNMODELLED, Width::Word, 0, true),
        Err(Abort::Unmodelled)
    );
    assert_eq!(mmu.fetch(0x0340_0000, true), Err(Abort::Unmodelled));
    assert_eq!(mmu.fetch(0x0340_0000, false), Err(Abort::Translation));
    assert_eq!(
        mmu.read(0x0200_0000, Width::Word, true),
        Err(Abort::Translation),
        "outside its ranges the tables answer"
    );
    assert_eq!(
        chips(&mmu).written,
        [
            (0x0340_0000, Width::Word, 0x1234),
            (0x0340_0002, Width::Half, 0xABCD)
        ]
    );
}

#[test]
fn a_write_a_page_refuses_in_a_device_s_range_is_the_device_s() {
    let (mut mmu, frame) = with_chips(0x0380_0000, READ_ONLY);
    mmu.words_mut(frame).unwrap()[0] = 0x55;
    assert_eq!(mmu.read(0x0380_0000, Width::Word, false), Ok(0x55));
    mmu.write(0x0380_0000, Width::Word, 9, true).unwrap();
    assert_eq!(
        mmu.read(0x0380_0000, Width::Word, true),
        Ok(0x55),
        "the page unwritten"
    );
    assert_eq!(chips(&mmu).written, [(0x0380_0000, Width::Word, 9)]);
    assert_eq!(
        mmu.write(0x0380_0000, Width::Word, 9, false),
        Err(Abort::Permission),
        "the tables' own refusal, which the device leaves"
    );
}

#[test]
fn a_device_is_refused_an_empty_range() {
    let mut mmu = Mmu::new(4).unwrap();
    assert_eq!(
        mmu.attach(Box::new(Chips::default()), 0x2000..0x2000),
        Err(MmuError::Placement)
    );
    assert!(mmu.device().is_none());
    assert_eq!(
        mmu.attach(Box::new(Chips::default()), 0x2000..0x2001),
        Ok(())
    );
    assert!(mmu.device().is_some());
}

#[test]
fn a_guard_refuses_the_accesses_it_concerns_and_no_others() {
    let mut mmu = Mmu::new(4).unwrap();
    let frame = mmu.allocate(FrameKind::Memory).unwrap();
    mmu.map(Table::Global, 0, frame, RW).unwrap();
    mmu.write(0x18, Width::Word, 3, true).unwrap();
    mmu.set_guards(vec![Watch {
        start: 0,
        length: 0x20,
        watching: Watching::Writes,
    }]);
    for _ in 0..2 {
        assert_eq!(
            mmu.write(0x18, Width::Word, 1, true),
            Err(Abort::Unmodelled)
        );
        assert_eq!(
            mmu.write(0x1F, Width::Byte, 1, false),
            Err(Abort::Unmodelled)
        );
    }
    assert_eq!(mmu.read(0x18, Width::Word, true), Ok(3), "reads pass");
    mmu.write(0x20, Width::Word, 5, true).unwrap();
    assert_eq!(mmu.read(0x20, Width::Word, false), Ok(5), "past it");
    assert!(mmu.fetch(0x18, true).is_ok(), "fetches pass");
    mmu.set_guards(Vec::new());
    mmu.write(0x18, Width::Word, 9, true).unwrap();
    assert_eq!(mmu.read(0x18, Width::Word, true), Ok(9), "the guard gone");
}

#[test]
fn the_physical_window_reaches_frames_in_use_by_number_and_privilege() {
    let mut mmu = Mmu::new(16).unwrap();
    let first = mmu.allocate(FrameKind::Memory).unwrap();
    let second = mmu.allocate(FrameKind::Memory).unwrap();
    mmu.map(Table::Global, 0x0100_0000, second, RW).unwrap();
    mmu.release(second).unwrap();
    let window = Physical {
        base: 0x0200_0000,
        span: 0x0100_0000,
        frames: 4,
        access: PRIVILEGED,
    };
    mmu.set_physical(Some(window)).unwrap();
    mmu.write(0x0200_1004, Width::Word, 0x77, true).unwrap();
    assert_eq!(mmu.read(0x0100_0004, Width::Word, false), Ok(0x77));
    assert_eq!(
        mmu.read(0x0200_5004, Width::Word, true),
        Ok(0x77),
        "repeated after its frames"
    );
    assert_eq!(
        mmu.read(0x0200_1004, Width::Word, false),
        Err(Abort::Permission)
    );
    assert_eq!(
        mmu.read(0x0200_2000, Width::Word, true),
        Err(Abort::Unmodelled),
        "a frame not in use"
    );
    assert_eq!(
        mmu.lookup(Table::Global, 0x0200_0000),
        Some((first, PRIVILEGED))
    );
    assert_eq!(mmu.lookup(Table::Global, 0x0200_2000), None);
    assert_eq!(mmu.lookup(Table::Global, 0x0300_0000), None, "past it");
    mmu.watch(second, 1, DISPLAY).unwrap();
    mmu.write(0x0200_1000, Width::Byte, 1, true).unwrap();
    let mut written = Vec::new();
    mmu.take_written(DISPLAY, |frame, granules| written.push((frame, granules)));
    assert_eq!(written, [(second, 1)], "a store through it is watched");
    mmu.release(first).unwrap();
    assert_eq!(
        mmu.read(0x0200_0000, Width::Word, true),
        Err(Abort::Unmodelled),
        "freed, and never cached"
    );
    assert_eq!(mmu.create_space(0x0200_1000), Err(MmuError::Placement));
    let space = mmu.create_space(0x0100_0000).unwrap();
    assert_eq!(
        mmu.set_extent(space, 0x0200_2000),
        Err(MmuError::Placement),
        "no space hides it"
    );
}

#[test]
fn a_physical_window_is_refused_below_a_space_or_past_the_top() {
    let mut mmu = Mmu::new(4).unwrap();
    mmu.create_space(0x0200_0000).unwrap();
    let window = |base, span| {
        Some(Physical {
            base,
            span,
            frames: 1,
            access: PRIVILEGED,
        })
    };
    assert_eq!(
        mmu.set_physical(window(0x0100_0000, 0x1000)),
        Err(MmuError::Placement)
    );
    assert_eq!(
        mmu.set_physical(window(0xFFFF_F000, 0x1000)),
        Err(MmuError::Placement),
        "it would wrap"
    );
    assert_eq!(
        mmu.set_physical(window(0x0300_0800, 0x1000)),
        Err(MmuError::Placement)
    );
    assert_eq!(mmu.set_physical(window(0x0300_0000, 0x1000)), Ok(()));
}

#[test]
fn allocation_takes_from_the_floor_up_then_below_and_never_past_the_memory() {
    let mut mmu = Mmu::new(8).unwrap();
    let early = mmu.allocate(FrameKind::Memory).unwrap();
    mmu.set_zones(Zones {
        floor: 2,
        memory: 4,
    });
    assert_eq!(mmu.used_memory(), 1, "counted again under the new zones");
    let taken: Vec<u32> = (0..3)
        .map(|_| mmu.allocate(FrameKind::Memory).unwrap().number())
        .collect();
    assert_eq!(taken, [2, 3, 1]);
    assert_eq!(
        mmu.allocate(FrameKind::Memory),
        Err(MmuError::Exhausted),
        "the memory is full"
    );
    assert_eq!(mmu.next_free(Frame::new(0)), None);
    let host = mmu.allocate_from(Frame::new(4), FrameKind::Host).unwrap();
    assert_eq!(host, Frame::new(4), "past the memory by number");
    assert_eq!((mmu.used(), mmu.used_memory()), (5, 4));
    mmu.release(early).unwrap();
    assert_eq!(mmu.used_memory(), 3);
    assert_eq!(mmu.next_free(Frame::new(0)), Some(early));
    mmu.release(host).unwrap();
    assert_eq!((mmu.used(), mmu.used_memory()), (3, 3));
}

/// `program` written at zero, each word checked against the text the
/// disassembler gives it, mapped at `address` for every mode.
fn code(mmu: &mut Mmu, address: u32, program: &[(u32, &str)]) {
    let frame = mmu.allocate(FrameKind::Memory).unwrap();
    for (n, &(word, text)) in (0u32..).zip(program) {
        let shown = crate::a32::decode(word, BIT26.isa)
            .map(|instruction| format!("{}", instruction.text(Set::A32, address + 4 * n)));
        assert_eq!(shown.as_deref(), Some(text), "{word:08X}");
        mmu.words_mut(frame).unwrap()[n as usize] = word;
    }
    mmu.map(Table::Global, address, frame, RW).unwrap();
    mmu.release(frame).unwrap();
}

fn supervisor(pc: u32) -> Cpu {
    let mut cpu = Cpu::new(&BIT26, 4);
    cpu.set_cpsr(Mode::Supervisor.bits()).unwrap();
    cpu.set_reg(Reg::PC, pc);
    cpu
}

#[test]
fn the_processor_stops_unexecuted_at_an_access_the_memory_does_not_model() {
    let (mut mmu, _) = with_chips(0x0300_1000, RW);
    code(
        &mut mmu,
        0x8000,
        &[
            (0xE581_0000, "STR     R0,[R1,#0]"),
            (0xE592_3000, "LDR     R3,[R2,#0]"),
            (0xE891_0070, "LDMIA   R1,{R4-R6}"),
        ],
    );
    let mut cpu = supervisor(0x8000);
    cpu.set_reg(Reg::field(1), UNMODELLED);
    cpu.set_reg(Reg::field(0), 0x42);
    let ran = cpu.run(&mut mmu, 4);
    assert_eq!(
        ran.stop,
        Stop::Unmodelled(Unmodelled::Access {
            address: UNMODELLED,
            write: true,
        })
    );
    assert_eq!((ran.executed, cpu.pc()), (0, 0x8000), "where it stands");

    let mut cpu = supervisor(0x8004);
    cpu.set_reg(Reg::field(2), 0x0340_0000);
    cpu.run(&mut mmu, 1);
    assert_eq!(cpu.reg(Reg::field(3)), 0xA6E5_0000, "a device's read");

    let guarded = Watch {
        start: 0x0300_1008,
        length: 4,
        watching: Watching::Accesses,
    };
    mmu.set_guards(vec![guarded]);
    let mut cpu = supervisor(0x8008);
    cpu.set_reg(Reg::field(1), 0x0300_1000);
    cpu.set_reg(Reg::field(6), 0x66);
    let ran = cpu.run(&mut mmu, 1);
    assert_eq!(
        ran.stop,
        Stop::Unmodelled(Unmodelled::Access {
            address: 0x0300_1008,
            write: false,
        }),
        "the third word of a block"
    );
    assert_eq!(
        (cpu.pc(), cpu.reg(Reg::field(6))),
        (0x8008, 0x66),
        "no register written"
    );

    let mut cpu = supervisor(0x0340_0000);
    let ran = cpu.run(&mut mmu, 1);
    assert_eq!(
        ran.stop,
        Stop::Unmodelled(Unmodelled::Access {
            address: 0x0340_0000,
            write: false,
        }),
        "a fetch"
    );
    assert_eq!(cpu.pc(), 0x0340_0000);
}
