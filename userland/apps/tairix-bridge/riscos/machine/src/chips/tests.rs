use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::memory::layout::SHARED;

use super::*;

const REFUSED: Abort = Abort::Translation;

fn write(chips: &mut Archimedes, address: u32, width: Width, value: u32) -> Result<(), Abort> {
    chips.write(address, width, value, true, REFUSED)
}

fn kept(chips: &mut Archimedes) -> Option<(Kind, u8, Why)> {
    chips.refused.take().map(|refusal| {
        (
            refusal.register.kind(),
            refusal.register.number(),
            refusal.why,
        )
    })
}

/// The chips' absence from a session laid out as `layout`.
const fn absent(layout: &'static Layout) -> Absent {
    Absent {
        layout: Some(layout),
        ..Absent::new()
    }
}

#[test]
fn a_privileged_write_reaches_tier_1_s_registers_and_every_other_is_refused_by_name() {
    let mut chips = Archimedes::new();
    assert_eq!(
        write(&mut chips, 0x0340_0000, Width::Word, 0x0C00_0F00),
        Ok(())
    );
    assert!(
        chips.vidc.waiting(),
        "palette register 3, from the next frame"
    );
    assert_eq!(
        write(&mut chips, 0x0362_0000 + (0x10 << 2), Width::Word, 0),
        Ok(())
    );
    assert_eq!(
        write(&mut chips, 0x0340_0000, Width::Word, 0x8000_0000),
        Err(Abort::Unmodelled)
    );
    assert_eq!(kept(&mut chips), Some((Kind::Timing, 0, Why::NotModelled)));
    assert_eq!(
        write(&mut chips, 0x0320_0048, Width::Byte, 1),
        Err(Abort::Unmodelled)
    );
    assert_eq!(kept(&mut chips), Some((Kind::TimerGo, 0, Why::NotModelled)));
    assert_eq!(
        write(&mut chips, 0x0380_0000, Width::Word, 0),
        Err(Abort::Unmodelled)
    );
    assert_eq!(
        kept(&mut chips),
        Some((Kind::Translator, 0, Why::NotModelled))
    );
    assert_eq!(
        chips.read(0x0320_0014, Width::Byte, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    assert_eq!(
        kept(&mut chips),
        Some((Kind::IocRequest, 0, Why::NotModelled))
    );
    assert_eq!(chips.fetch(0x0350_0000, true, REFUSED), Abort::Unmodelled);
    assert_eq!(kept(&mut chips), Some((Kind::LowRom, 0, Why::NotModelled)));
}

/// Every word of the I/O space, read and written: answered where the
/// boundary's table says tier 1 models that, and nowhere else.
#[test]
fn the_io_space_answers_where_the_table_says_tier_1_does() {
    let mut chips = Archimedes::new();
    let mut answered = 0u32;
    for address in (place::IO.start..place::IO.end).step_by(4) {
        for write in [false, true] {
            let done = if write {
                let stored = chips.write(address, Width::Byte, 0xFF, true, REFUSED);
                if chips.ioc.timer.asks() {
                    assert_eq!(stored, Err(Abort::Unmodelled), "stopped for the moment");
                    chips.ioc.timer.learn(Some(Moment::START));
                    chips.write(address, Width::Byte, 0xFF, true, REFUSED)
                } else {
                    stored
                }
            } else {
                chips.read(address, Width::Byte, true, REFUSED).map(drop)
            };
            let register = register_at(address, write, 0).expect("one of the space's");
            let modelled = register.tier(write) == Some(Tier::One);
            let expected = if modelled {
                Ok(())
            } else {
                Err(Abort::Unmodelled)
            };
            assert_eq!(done, expected, "&{address:X} {write} {register:?}");
            answered += u32::from(modelled);
        }
    }
    assert!(answered > 0x2_0000, "Econet's bank alone");
}

/// A bank nothing is fitted to leaves the bus's lines high in every lane,
/// and IOC's registers drive the lowest alone.
#[test]
fn a_read_of_each_width_takes_its_lanes_of_the_bus() {
    let mut chips = Archimedes::new();
    let mut read = |address, width| chips.read(address, width, true, REFUSED);
    let (econet, status) = (0x033A_0000, 0x0320_0010);
    assert_eq!(read(econet, Width::Word), Ok(u32::MAX));
    assert_eq!(read(econet + 2, Width::Half), Ok(0xFFFF));
    assert_eq!(read(econet + 1, Width::Byte), Ok(0xFF));
    assert_eq!(read(status, Width::Word), Ok(0xFFFF_FFC0));
    assert_eq!(read(status, Width::Half), Ok(0xFFC0));
    assert_eq!(read(status, Width::Byte), Ok(0xC0));
    assert_eq!(read(status + 1, Width::Byte), Ok(0xFF), "a lane IOC leaves");
}

#[test]
fn user_mode_is_left_to_the_tables_but_for_reading_the_roms() {
    let mut chips = Archimedes::new();
    assert_eq!(
        chips.write(0x0340_0000, Width::Word, 0, false, REFUSED),
        Err(REFUSED)
    );
    assert_eq!(
        chips.read(0x0320_0000, Width::Word, false, REFUSED),
        Err(REFUSED)
    );
    assert_eq!(kept(&mut chips), None, "an abort, as MEMC gives User mode");
    assert_eq!(
        chips.read(0x0390_0000, Width::Word, false, REFUSED),
        Err(Abort::Unmodelled),
        "any mode reads ROM"
    );
    assert_eq!(kept(&mut chips), Some((Kind::HighRom, 0, Why::NotModelled)));
}

#[test]
fn a_narrow_store_to_vidc1_carries_its_value_in_every_lane_as_the_arm_drives_the_bus() {
    let mut chips = Archimedes::new();
    assert_eq!(write(&mut chips, 0x0340_0000, Width::Byte, 0x4C), Ok(()));
    let taken = chips.vidc.take();
    assert_eq!(
        taken[Colour::pointer(3).expect("a cursor colour").index()].map(|pending| pending.value),
        Some(0x4C4C & 0x1FFF),
        "&4C4C4C4C names cursor colour 3, its top six bits 19"
    );
}

#[test]
fn a_colour_changed_twice_in_a_frame_is_kept_as_a_raster_effect() {
    let mut chips = Archimedes::new();
    let border = 0x4000_0000;
    assert_eq!(
        write(&mut chips, 0x0340_0000, Width::Word, border | 0xF),
        Ok(())
    );
    assert_eq!(
        write(&mut chips, 0x0340_0000, Width::Word, border | 0xF0),
        Err(Abort::Unmodelled)
    );
    let refusal = chips.refused.take().unwrap();
    assert_eq!(
        refusal.register,
        Register::checked(Kind::Border, 0).unwrap()
    );
    assert_eq!((refusal.why, refusal.write), (Why::RasterEffect, true));
}

#[test]
fn absent_chips_stop_a_privileged_access_where_nothing_is_mapped() {
    let unlaid = SHARED.stacks.undefined.end;
    assert!(
        unlaid < SHARED.host.start && reaches_chips(&SHARED, unlaid),
        "between the stacks and the host pages"
    );
    let mut absent = absent(&SHARED);
    assert_eq!(
        absent.write(unlaid, Width::Word, 0, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    let refusal = absent.refused.take().unwrap();
    assert_eq!(
        (refusal.register.kind(), refusal.why),
        (Kind::Translator, Why::NotModelled)
    );
    assert_eq!(
        absent.read(unlaid, Width::Word, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    assert_eq!(
        absent.refused.take().unwrap().register.kind(),
        Kind::HighRom
    );
    assert_eq!(
        absent.read(unlaid, Width::Word, false, REFUSED),
        Err(REFUSED)
    );
    assert_eq!(absent.fetch(unlaid, false, REFUSED), REFUSED);
    assert!(absent.refused.is_none(), "User mode's are the tables'");
}

/// Timer 1 answers where the chips are absent, and as they do: to a
/// privileged mode, where the tables map nothing.
#[test]
fn absent_chips_have_timer_1_and_no_other() {
    let mut absent = absent(&SHARED);
    let (high, go) = (0x0320_0054, 0x0320_0058);
    assert_eq!(
        absent.write(high, Width::Byte, 0x32, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    assert!(absent.timer.asks() && absent.refused.is_none());
    absent.timer.learn(Some(Moment::START));
    assert_eq!(
        absent.write(high, Width::Byte, 0x32, true, REFUSED),
        Ok(()),
        "made again"
    );
    assert_eq!(
        absent.read(high, Width::Word, true, REFUSED),
        Ok(0xFFFF_FFFF),
        "as last copied out, never yet"
    );
    assert_eq!(
        absent.read(go, Width::Byte, true, REFUSED),
        Ok(0xFF),
        "a command reads as nothing"
    );
    for (privileged, refused) in [(false, REFUSED), (true, Abort::Permission)] {
        assert_eq!(
            absent.read(high, Width::Byte, privileged, refused),
            Err(refused)
        );
        assert_eq!(
            absent.write(high, Width::Byte, 0, privileged, refused),
            Err(refused)
        );
    }
    assert!(!absent.timer.asks(), "neither reached it");
    let timer_0_go = 0x0320_0048;
    assert_eq!(
        absent.write(timer_0_go, Width::Byte, 0, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    let refusal = absent.refused.take().expect("refused by name");
    assert_eq!(
        (refusal.register.kind(), refusal.why),
        (Kind::TimerGo, Why::NotModelled)
    );
}

#[test]
fn absent_chips_leave_a_mapped_page_and_a_guard_page_to_the_tables() {
    let mut absent = absent(&SHARED);
    let overflow = SHARED.stacks.supervisor.start - 4;
    for (address, refused, what) in [
        (overflow, REFUSED, "a stack's guard page"),
        (
            SHARED.host.start,
            Abort::Permission,
            "a host page, read-only",
        ),
        (
            SHARED.stacks.undefined.end,
            Abort::Permission,
            "a page mapped at a chip's address",
        ),
    ] {
        assert_eq!(
            absent.write(address, Width::Word, 0, true, refused),
            Err(refused),
            "{what}"
        );
    }
    assert!(absent.refused.is_none());
    for (address, what) in [
        (place::VIDC.start, "the RMA's room, unmapped"),
        (
            SHARED.system_heap.end - 4,
            "the system heap's room, unmapped",
        ),
    ] {
        assert_eq!(
            absent.write(address, Width::Word, 0, true, REFUSED),
            Err(Abort::Unmodelled),
            "{what}: a chip's address the layout maps nothing at"
        );
        assert!(absent.refused.take().is_some());
    }
    let mut unlearnt = Absent::new();
    assert_eq!(
        unlearnt.write(SHARED.stacks.undefined.end, Width::Word, 0, true, REFUSED),
        Err(REFUSED),
        "no layout learnt"
    );
}

#[test]
fn absent_chips_name_machine_mode_only_where_it_answers_the_access() {
    let mut absent = absent(&SHARED);
    let mut stopped = |address: u32, write: bool, value: u32| {
        let abort = if write {
            absent
                .write(address, Width::Word, value, true, REFUSED)
                .err()
        } else {
            absent.read(address, Width::Word, true, REFUSED).err()
        };
        assert_eq!(abort, Some(Abort::Unmodelled), "&{address:X}");
        absent
            .refused
            .take()
            .map(|refusal| (refusal.register.kind(), refusal.why))
    };
    let vend = place::MEMC.start + (2 << 17);
    for (address, write, value, kind) in [
        (place::VIDC.start, true, 1 << 26, Kind::Palette),
        (vend, true, 0, Kind::Vend),
        (place::PHYSICAL.start, false, 0, Kind::PhysicalRam),
        (0x0320_0000, false, 0, Kind::IocControl),
        (0x0320_0010, false, 0, Kind::IocStatus),
        (0x033A_0000, false, 0, Kind::Bank),
        (0x033A_0000, true, 0x82, Kind::Bank),
    ] {
        assert_eq!(
            stopped(address, write, value),
            Some((kind, Why::NotMachineMode)),
            "machine mode answers {kind:?}"
        );
    }
    for (address, write, kind) in [
        (0x0320_0000, true, Kind::IocControl),
        (0x0320_0020, false, Kind::IocStatus),
        (place::IO.start, false, Kind::LowerIo),
        (place::VIDC.start, false, Kind::LowRom),
        (place::HIGH_ROM.start, true, Kind::Translator),
    ] {
        assert_eq!(
            stopped(address, write, 0),
            Some((kind, Why::NotModelled)),
            "machine mode refuses {kind:?} too"
        );
    }
}
