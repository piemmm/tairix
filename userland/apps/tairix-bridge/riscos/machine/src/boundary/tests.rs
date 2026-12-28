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
                assert_eq!(
                    Register::checked(register.kind(), register.number()),
                    Some(register),
                    "&{address:X}: {register:?}"
                );
                assert!(
                    region.contains(&register.kind().chip()),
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
    assert_eq!(
        slot(20),
        Register::numbered(Kind::VidcReserved, 0),
        "&50, the first reserved"
    );
    assert_eq!(slot(24), Register::numbered(Kind::Stereo, 7), "&60");
    assert_eq!(slot(25), Register::numbered(Kind::Stereo, 0), "&64");
    assert_eq!(slot(31), Register::numbered(Kind::Stereo, 6), "&7C");
    assert_eq!(slot(32), Register::numbered(Kind::Timing, 0), "&80, HCR");
    assert_eq!(slot(47), Register::numbered(Kind::Timing, 15), "&BC, VCER");
    assert_eq!(slot(48), Register::of(Kind::SoundFrequency), "&C0");
    assert_eq!(slot(49), Register::numbered(Kind::VidcReserved, 4), "&C4");
    assert_eq!(slot(56), Register::of(Kind::VidcControl), "&E0");
    assert_eq!(
        slot(63),
        Register::numbered(Kind::VidcReserved, 17),
        "&FC, the last reserved"
    );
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
fn a_reserved_register_is_numbered_by_its_slot_s_place_among_those_vidc1_reserves() {
    let mut numbers = 0..RESERVED_SLOTS;
    for slot in 0..64u8 {
        let register = vidc(u32::from(slot) << 26);
        if register.kind() != Kind::VidcReserved {
            continue;
        }
        assert_eq!(Some(register.number()), numbers.next(), "slot {slot}");
        assert_eq!(
            register.to_string(),
            format!("the reserved register address &{:02X}", 4 * u32::from(slot))
        );
    }
    assert_eq!(numbers.next(), None, "every reserved slot named");
    assert_eq!(Register::checked(Kind::VidcReserved, RESERVED_SLOTS), None);
    assert_eq!(
        Register::checked(Kind::VidcReserved, 63),
        None,
        "slot 63 is reserved register 17"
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
        assert_eq!(ioc(0x0320_0000 + unused).kind(), Kind::IocUnused);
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
    let latches = Register::numbered(Kind::Bank, 5);
    for cycle in [0, 1, 2, 3] {
        let bank = 0x0325_0000 + (cycle << 19);
        assert_eq!(at(bank + 0x10, true, 0), Register::of(Kind::PrinterData));
        assert_eq!(at(bank + 0x10, false, 0), latches, "written only");
        assert_eq!(at(bank + 0x50, false, 0), Register::of(Kind::ExtensionId));
        assert_eq!(at(bank + 0x50, true, 0), latches, "read only");
        assert_eq!(at(bank + 0x18, true, 0), latches, "the drives' latch");
    }
    assert_eq!(ioc(0x0300_0000), Register::of(Kind::LowerIo));
}

#[test]
fn memc_s_registers_are_named_by_a19_to_a17_and_carry_their_value_in_a16_to_a2() {
    let memc = |selector: u32| at(0x0360_0000 + (selector << 17), true, 0).kind();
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
    assert_eq!(at(0x0380_0000, true, 0).kind(), Kind::Translator);
    assert_eq!(at(0x0380_0000, false, 0).kind(), Kind::HighRom);
    assert_eq!(at(0x0360_0000, false, 0).kind(), Kind::LowRom);
    assert_eq!(at(0x0340_0000, false, 0).kind(), Kind::LowRom);
}

#[test]
fn the_vectors_are_the_boundary_s_for_writes_and_physical_ram_for_both() {
    assert_eq!(at(0x1C, true, 0).kind(), Kind::Vectors);
    assert_eq!(register_at(0x1C, false, 0), None, "read, they are memory");
    assert_eq!(register_at(0x20, true, 0), None, "past them");
    assert_eq!(at(0x0200_0000, false, 0).kind(), Kind::PhysicalRam);
    assert_eq!(at(0x02FF_FFFC, true, 0).kind(), Kind::PhysicalRam);
}

#[test]
fn tier_1_models_the_colours_the_addresses_and_what_a_program_looking_for_hardware_reaches() {
    for &kind in &KINDS {
        for number in kind.numbers() {
            let register = Register::checked(kind, number).unwrap();
            let either = matches!(
                (kind, number),
                (
                    Kind::Palette
                        | Kind::Border
                        | Kind::CursorColour
                        | Kind::Vinit
                        | Kind::Vstart
                        | Kind::Vend
                        | Kind::Cinit,
                    _
                ) | (Kind::Bank, 2)
                    | (
                        Kind::TimerLow | Kind::TimerHigh | Kind::TimerGo | Kind::TimerLatch,
                        1
                    )
            );
            let read = matches!(
                (kind, number),
                (Kind::IocControl | Kind::IocStatus | Kind::ExtensionId, 0)
            );
            let written = kind == Kind::PrinterData;
            let one = |write| register.tier(write) == Some(Tier::One);
            assert_eq!(one(true), either || written, "{register:?} written");
            assert_eq!(one(false), either || read, "{register:?} read");
        }
    }
    let control = Register::of(Kind::IocControl);
    assert_eq!(control.tier(true), Some(Tier::Two));
    assert_eq!(control.split(), Some((0b11, Tier::Three)), "I²C");
    let bank = |number| Register::numbered(Kind::Bank, number);
    assert_eq!(bank(1).tier(false), Some(Tier::Three));
    assert_eq!(bank(4).tier(false), None, "expansion cards");
    assert_eq!(bank(5).tier(true), None, "the drives' latches");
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
        refusal(Register::numbered(Kind::TimerGo, 0), true, Why::NotModelled),
        "it wrote timer 0's go command of IOC at &3200000, which tier 2 of machine mode models"
    );
    assert_eq!(
        refusal(Register::of(Kind::IocControl), true, Why::NotModelled),
        "it wrote the control register of IOC at &3200000, which tier 2 models, its I²C lines tier 3"
    );
    assert_eq!(
        refusal(Register::numbered(Kind::Bank, 4), false, Why::NotModelled),
        "it read the expansion cards, on IOC's bank 4 at &3200000, which no tier of machine mode models"
    );
    for (register, write, text) in [
        (
            Register::numbered(Kind::Bank, 2),
            false,
            "it read Econet, on IOC's bank 2 at &3200000",
        ),
        (
            Register::of(Kind::PrinterData),
            true,
            "it wrote the printer's data latch, on IOC's bank 5 at &3200000",
        ),
        (
            Register::of(Kind::ExtensionId),
            false,
            "it read the I/O extension block's identity, on IOC's bank 5 at &3200000",
        ),
        (
            Register::numbered(Kind::IocStatus, 0),
            false,
            "it read IRQ A status of IOC at &3200000",
        ),
    ] {
        assert_eq!(
            refusal(register, write, Why::NotMachineMode),
            format!("{text}, which only machine mode models")
        );
    }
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

#[test]
fn a_place_that_names_itself_or_says_why_nothing_models_it_is_told_in_order() {
    let told = |kind, address, write, why| {
        Refusal {
            register: Register::of(kind),
            address,
            write,
            why,
        }
        .to_string()
    };
    assert_eq!(
        told(Kind::LowRom, 0x0340_0000, false, Why::NotModelled),
        "it read low ROM at &3400000, which this machine does not fit"
    );
    assert_eq!(
        told(Kind::HighRom, 0x0390_0000, false, Why::NotModelled),
        "it read RISC OS 3.1's ROM at &3900000, which TAIRiX Bridge does not provide"
    );
    assert_eq!(
        told(Kind::HighRom, 0x03E4_0000, false, Why::NotMachineMode),
        "it read RISC OS 3.1's ROM at &3E40000, which TAIRiX Bridge does not provide"
    );
    assert_eq!(
        told(Kind::PhysicalRam, 0x02FF_F000, false, Why::NotModelled),
        "it read a page of physically mapped RAM no part of RISC OS holds at &2FFF000, which tier 2 of machine mode models"
    );
    assert_eq!(
        told(Kind::Vectors, 0x1C, true, Why::NotModelled),
        "it wrote the processor vectors at &1C, which tier 2 of machine mode models"
    );
    assert_eq!(
        told(Kind::LowerIo, 0x0300_0000, false, Why::NotMachineMode),
        "it read the I/O space below IOC's at &3000000, which no tier of machine mode models"
    );
    assert_eq!(
        told(Kind::Translator, 0x03E4_0000, true, Why::NotMachineMode),
        "it wrote the logical-to-physical address translator of MEMC at &3E40000, which only machine mode models"
    );
}
