use super::*;
use crate::boundary::Register;

const REFUSED: Abort = Abort::Translation;

fn write(chips: &mut Archimedes, address: u32, width: Width, value: u32) -> Result<(), Abort> {
    chips.write(address, width, value, true, REFUSED)
}

fn kept(chips: &mut Archimedes) -> Option<(Kind, u8, Why)> {
    chips
        .refused
        .take()
        .map(|refusal| (refusal.register.kind, refusal.register.number, refusal.why))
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
        chips.read(0x0320_0010, Width::Byte, true, REFUSED),
        Err(Abort::Unmodelled),
        "tier 1 models no read"
    );
    assert_eq!(
        kept(&mut chips),
        Some((Kind::IocStatus, 0, Why::NotModelled))
    );
    assert_eq!(chips.fetch(0x0350_0000, true, REFUSED), Abort::Unmodelled);
    assert_eq!(kept(&mut chips), Some((Kind::LowRom, 0, Why::NotModelled)));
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
        taken[Colour::Pointer(3).index()].map(|pending| pending.value),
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
fn absent_chips_stop_a_privileged_access_and_leave_user_mode_s_to_the_tables() {
    let mut absent = Absent::default();
    assert_eq!(
        absent.write(0x0340_0000, Width::Word, 0, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    let refusal = absent.refused.take().unwrap();
    assert_eq!(
        (refusal.register.kind, refusal.why),
        (Kind::Palette, Why::NotMachineMode)
    );
    assert_eq!(
        absent.read(0x0200_0000, Width::Word, true, REFUSED),
        Err(Abort::Unmodelled)
    );
    assert_eq!(
        absent.refused.take().unwrap().register.kind,
        Kind::PhysicalRam
    );
    assert_eq!(
        absent.read(0x0320_0000, Width::Word, false, REFUSED),
        Err(REFUSED)
    );
    assert_eq!(absent.fetch(0x0320_0000, false, REFUSED), REFUSED);
    assert!(absent.refused.is_none());
}
