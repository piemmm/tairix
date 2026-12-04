use alloc::format;
use alloc::string::ToString;

use super::*;

fn at(address: u32, write: bool, value: u32) -> Register {
    register_at(address, write, value).unwrap_or_else(|| panic!("&{address:X} decodes"))
}

#[test]
fn kinds_are_numbered_by_their_place() {
    for (place, &kind) in KINDS.iter().enumerate() {
        assert_eq!(usize::from(kind.index()), place, "{kind:?}");
        assert_eq!(Kind::from_index(kind.index()), Some(kind));
    }
    assert_eq!(Kind::from_index(u8::try_from(KINDS.len()).unwrap()), None);
}

#[test]
fn the_whole_space_decodes_to_one_register_each_of_the_chip_its_address_names() {
    let mut walked = 0u64;
    for address in (place::CHIPS.start..place::CHIPS.end).step_by(4) {
        let region = match address {
            a if place::IOC.contains(&a) => [Chip::Ioc, Chip::Peripherals],
            a if place::IO.contains(&a) => [Chip::Peripherals, Chip::Peripherals],
            a if place::HIGH_ROM.contains(&a) => [Chip::Memc, Chip::Rom],
            a if place::MEMC.contains(&a) => [Chip::Memc, Chip::Rom],
            _ => [Chip::Vidc1, Chip::Rom],
        };
        for write in [false, true] {
            let values: &[u32] = if write && place::VIDC.contains(&address) {
                &[0, 1 << 26, 0xFC00_0000]
            } else {
                &[0]
            };
            for &value in values {
                let register = at(address, write, value);
                assert!(
                    register.kind.numbers().contains(&register.number),
                    "&{address:X}: {register:?}"
                );
                assert!(
                    region.contains(&register.kind.chip()),
                    "&{address:X} {write}: {register:?}"
                );
                walked += 1;
            }
        }
    }
    assert!(walked > 8_000_000, "every word read and written");
    assert_eq!(register_at(0x0400_0000, false, 0), None, "past the chips");
    assert_eq!(register_at(0x01FF_FFFC, true, 0), None, "logical RAM");
}

#[test]
fn every_vidc1_register_slot_is_named_by_a_written_word_s_top_six_bits() {
    let slot = |n: u32| vidc(n << 26);
    for n in 0u8..16 {
        assert_eq!(slot(n.into()), Register::numbered(Kind::Palette, n));
    }
    assert_eq!(slot(16), Register::of(Kind::Border));
    assert_eq!(slot(17), Register::numbered(Kind::CursorColour, 1));
    assert_eq!(slot(19), Register::numbered(Kind::CursorColour, 3));
    assert_eq!(slot(20).kind, Kind::VidcReserved, "&50");
    assert_eq!(slot(24), Register::numbered(Kind::Stereo, 7), "&60");
    assert_eq!(slot(25), Register::numbered(Kind::Stereo, 0), "&64");
    assert_eq!(slot(31), Register::numbered(Kind::Stereo, 6), "&7C");
    assert_eq!(slot(32), Register::numbered(Kind::Timing, 0), "&80, HCR");
    assert_eq!(slot(47), Register::numbered(Kind::Timing, 15), "&BC, VCER");
    assert_eq!(slot(48), Register::of(Kind::SoundFrequency), "&C0");
    assert_eq!(slot(49).kind, Kind::VidcReserved, "&C4");
    assert_eq!(slot(56), Register::of(Kind::VidcControl), "&E0");
    assert_eq!(slot(63).kind, Kind::VidcReserved, "&FC");
    assert_eq!(
        vidc(0x40FF_FFFF),
        Register::of(Kind::Border),
        "bits 25 and 24, and the value, choose nothing"
    );
    assert_eq!(
        at(0x0357_FFFC, true, 0x1000_0000),
        Register::numbered(Kind::Palette, 4),
        "anywhere VIDC1 is written"
    );
}

#[test]
fn ioc_answers_with_a21_its_bank_in_a18_to_a16_and_its_registers_in_a6_to_a2() {
    let ioc = |address: u32| at(address, false, 0);
    for cycle in [0, 1, 2, 3] {
        let base = 0x0320_0000 + (cycle << 19);
        assert_eq!(ioc(base), Register::of(Kind::IocControl), "{cycle}");
    }
    assert_eq!(ioc(0x0320_0004), Register::of(Kind::IocSerial));
    assert_eq!(ioc(0x0320_0010), Register::numbered(Kind::IocStatus, 0));
    assert_eq!(ioc(0x0320_0014), Register::numbered(Kind::IocRequest, 0));
    assert_eq!(
        at(0x0320_0014, true, 0),
        Register::of(Kind::IocClear),
        "a write there clears"
    );
    assert_eq!(ioc(0x0320_0028), Register::numbered(Kind::IocMask, 1));
    assert_eq!(ioc(0x0320_0034), Register::numbered(Kind::IocRequest, 2));
    assert_eq!(ioc(0x0320_0040), Register::numbered(Kind::TimerLow, 0));
    assert_eq!(ioc(0x0320_0054), Register::numbered(Kind::TimerHigh, 1));
    assert_eq!(ioc(0x0320_0068), Register::numbered(Kind::TimerGo, 2));
    assert_eq!(ioc(0x0320_007C), Register::numbered(Kind::TimerLatch, 3));
    for unused in [0x08, 0x0C, 0x1C, 0x2C, 0x3C] {
        assert_eq!(ioc(0x0320_0000 + unused).kind, Kind::IocUnused);
    }
    assert_eq!(
        ioc(0x0331_0000),
        Register::numbered(Kind::Bank, 1),
        "the 1772"
    );
    assert_eq!(
        ioc(0x033A_0000),
        Register::numbered(Kind::Bank, 2),
        "Econet"
    );
    assert_eq!(ioc(0x0324_0000), Register::numbered(Kind::Bank, 4), "cards");
    assert_eq!(ioc(0x0300_0000), Register::of(Kind::LowerIo));
}

#[test]
fn memc_s_registers_are_named_by_a19_to_a17_and_carry_their_value_in_a16_to_a2() {
    let memc = |selector: u32| at(0x0360_0000 + (selector << 17), true, 0).kind;
    let kinds = [
        Kind::Vinit,
        Kind::Vstart,
        Kind::Vend,
        Kind::Cinit,
        Kind::Sstart,
        Kind::SendN,
        Kind::Sptr,
        Kind::MemcControl,
    ];
    for (selector, kind) in (0..).zip(kinds) {
        assert_eq!(memc(selector), kind);
    }
    assert_eq!(dma_address(0x0360_0000 + (0x1234 << 2)), 0x1_2340);
    assert_eq!(
        dma_address(0x0361_FFFC),
        0x7_FFF0,
        "the half mebibyte DMA reaches"
    );
    assert_eq!(dma_address(0x0360_0003), 0, "A1 and A0 carry nothing");
    assert_eq!(at(0x0380_0000, true, 0).kind, Kind::Translator);
    assert_eq!(at(0x0380_0000, false, 0).kind, Kind::HighRom);
    assert_eq!(at(0x0360_0000, false, 0).kind, Kind::LowRom);
    assert_eq!(at(0x0340_0000, false, 0).kind, Kind::LowRom);
}

#[test]
fn the_vectors_are_the_boundary_s_for_writes_and_physical_ram_for_both() {
    assert_eq!(at(0x1C, true, 0).kind, Kind::Vectors);
    assert_eq!(register_at(0x1C, false, 0), None, "read, they are memory");
    assert_eq!(register_at(0x20, true, 0), None, "past them");
    assert_eq!(at(0x0200_0000, false, 0).kind, Kind::PhysicalRam);
    assert_eq!(at(0x02FF_FFFC, true, 0).kind, Kind::PhysicalRam);
}

#[test]
fn tier_1_models_vidc1_s_colours_and_memc_s_video_and_cursor_addresses_alone() {
    for &kind in &KINDS {
        for number in kind.numbers() {
            let register = Register::checked(kind, number).unwrap();
            let one = matches!(
                kind,
                Kind::Palette
                    | Kind::Border
                    | Kind::CursorColour
                    | Kind::Vinit
                    | Kind::Vstart
                    | Kind::Vend
                    | Kind::Cinit
            );
            assert_eq!(register.tier() == Some(Tier::One), one, "{register:?}");
        }
    }
    let control = Register::of(Kind::IocControl);
    assert_eq!(control.tier(), Some(Tier::Two));
    assert_eq!(control.split(), Some((0b11, Tier::Three)), "I²C");
    assert_eq!(Register::numbered(Kind::Bank, 1).tier(), Some(Tier::Three));
    assert_eq!(Register::numbered(Kind::Bank, 2).tier(), None, "Econet");
    assert_eq!(
        Register::checked(Kind::Bank, 0),
        None,
        "bank 0 is IOC's own"
    );
    assert_eq!(Register::checked(Kind::Palette, 16), None);
}

#[test]
fn a_refusal_says_what_was_reached_and_which_tier_models_it() {
    let refusal = |register, write, why| {
        Refusal {
            register,
            address: 0x0320_0000,
            write,
            why,
        }
        .to_string()
    };
    assert_eq!(
        refusal(Register::numbered(Kind::TimerGo, 1), true, Why::NotModelled),
        "it wrote timer 1's go command of IOC at &3200000, which tier 2 of machine mode models"
    );
    assert_eq!(
        refusal(Register::of(Kind::IocControl), false, Why::NotModelled),
        "it read the control register of IOC at &3200000, which tier 2 models, its I²C lines tier 3"
    );
    assert_eq!(
        refusal(Register::numbered(Kind::Bank, 2), false, Why::NotModelled),
        "it read Econet, on IOC's bank 2 of the peripherals at &3200000, which no tier of machine mode models"
    );
    assert!(refusal(
        Register::numbered(Kind::Palette, 3),
        true,
        Why::RasterEffect
    )
    .contains("palette register 3 of VIDC1 at &3200000, changing it twice in one frame"));
    assert!(
        refusal(Register::of(Kind::Vinit), true, Why::NotMachineMode)
            .ends_with("which only machine mode models")
    );
    let timing = format!("{}", Register::numbered(Kind::Timing, 12));
    assert_eq!(timing, "the vertical display end register");
}
