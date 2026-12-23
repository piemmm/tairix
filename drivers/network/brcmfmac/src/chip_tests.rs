use super::*;
use crate::mock::{erom, CountingDelay, Dongle, ModelCore, CORES, EROM_BASE, RAMBASE, RAMSIZE};

fn recognised(revision: u8) -> (Backplane<Dongle>, Chip) {
    let mut bp = Backplane::new(Dongle::new(revision));
    let chip = Chip::recognise(&mut bp, &CountingDelay::default()).expect("the model is a 4345");
    (bp, chip)
}

#[test]
fn a_4345_is_recognised_with_its_cores_and_ram() {
    let (_, chip) = recognised(6);
    assert_eq!(chip.id, CHIP_4345);
    assert_eq!(chip.revision, 6);
    assert_eq!(chip.rambase, RAMBASE);
    assert_eq!(chip.ramsize, RAMSIZE);
    let arm = chip.core(core_id::ARM_CR4).expect("its processor");
    assert_eq!((arm.base, arm.wrap), (CORES[2].base, Some(CORES[2].wrap)));
    assert_eq!(
        chip.core(core_id::CHIPCOMMON).map(|c| c.wrap),
        Some(Some(CORES[0].wrap))
    );
    let pmu = chip.core(core_id::PMU).expect("its power-management unit");
    assert_eq!(
        pmu.wrap, None,
        "a core without a wrapper keeps its registers"
    );
    assert_eq!(chip.pmu_revision, 24);
}

#[test]
fn another_chip_or_none_is_refused() {
    let mut dongle = Dongle::new(6);
    dongle.set_word(ENUM_BASE, 0x1000_4330);
    assert_eq!(
        Chip::recognise(&mut Backplane::new(dongle), &CountingDelay::default()),
        Err(ChipError::Unsupported {
            id: 0x4330,
            revision: 0
        })
    );
    let mut dongle = Dongle::new(6);
    dongle.set_word(ENUM_BASE, u32::MAX);
    assert_eq!(
        Chip::recognise(&mut Backplane::new(dongle), &CountingDelay::default()),
        Err(ChipError::Absent)
    );
}

#[test]
fn a_rom_without_an_end_is_refused_within_its_span() {
    let mut dongle = Dongle::new(6);
    let words = erom(&CORES);
    for index in 0..1100u32 {
        let word = words
            .get(index as usize)
            .copied()
            .filter(|&word| word != 0xF)
            .unwrap_or(0x0000_0002);
        dongle.set_word(EROM_BASE + 4 * index, word);
    }
    assert_eq!(
        Chip::recognise(&mut Backplane::new(dongle), &CountingDelay::default()),
        Err(ChipError::Enumeration)
    );
}

/// Regression: a ROM pointer near the top of the address space saturated
/// the walk's end, and the walk's step overflowed.
#[test]
fn a_rom_pointer_that_runs_off_the_address_space_is_refused() {
    for pointer in [u32::MAX - 3, u32::MAX - 4 * 16, EROM_BASE + 2] {
        let mut dongle = Dongle::new(6);
        dongle.set_word(ENUM_BASE + 0xFC, pointer);
        assert_eq!(
            Chip::recognise(&mut Backplane::new(dongle), &CountingDelay::default()),
            Err(ChipError::Enumeration),
            "{pointer:#x}"
        );
    }
}

#[test]
fn a_chip_lacking_its_processor_is_refused() {
    let mut dongle = Dongle::new(6);
    let without: [ModelCore; 3] = [CORES[0], CORES[1], CORES[3]];
    for (index, word) in erom(&without).into_iter().enumerate() {
        dongle.set_word(EROM_BASE + 4 * u32::try_from(index).unwrap(), word);
    }
    assert_eq!(
        Chip::recognise(&mut Backplane::new(dongle), &CountingDelay::default()),
        Err(ChipError::MissingCore(core_id::ARM_CR4))
    );
}

/// Regression: the processor's RAM was sized through its registers while it
/// was still held in reset, where it answers nothing.
#[test]
fn recognising_the_chip_halts_its_processor_and_holds_its_mac_in_reset() {
    let (mut bp, _) = recognised(6);
    let arm = CORES[2].wrap;
    let mac = CORES[1].wrap;
    assert_eq!(bp.card().word(arm + 0x408), 0x21, "clocked and halted");
    assert_eq!(bp.card().word(arm + 0x800), 0, "out of reset");
    assert_eq!(
        bp.card().word(mac + 0x408),
        0x07,
        "the PHY clocked, the MAC forced"
    );
    assert_eq!(bp.card().word(mac + 0x800), 1, "held in reset");
}

#[test]
fn starting_clears_the_interrupts_places_the_vector_and_runs_the_processor() {
    let (mut bp, chip) = recognised(6);
    bp.card().set_word(CORES[3].base + 0x20, 0x40);
    chip.start(&mut bp, &CountingDelay::default(), 0xEA00_0012)
        .unwrap();
    assert_eq!(
        bp.card().word(CORES[3].base + 0x20),
        0,
        "every interrupt cleared"
    );
    assert_eq!(bp.card().word(0), 0xEA00_0012, "the vector at zero");
    assert_eq!(
        bp.card().word(CORES[2].wrap + 0x408),
        0x01,
        "clocked and running"
    );
    assert_eq!(bp.card().word(CORES[2].wrap + 0x800), 0);
}

#[test]
fn save_restore_is_read_from_the_power_unit() {
    let (mut bp, chip) = recognised(6);
    assert!(!chip.save_restore(&mut bp).unwrap());
    bp.card().set_word(ENUM_BASE + 0x654, 0x4);
    assert!(chip.save_restore(&mut bp).unwrap());
    assert_eq!(
        bp.card().word(ENUM_BASE + 0x650),
        3,
        "chip control register 3"
    );
}

#[test]
fn the_window_is_placed_once_for_words_inside_it() {
    let mut bp = Backplane::new(Dongle::new(6));
    bp.read32(ENUM_BASE).unwrap();
    let placed = bp.card().batches;
    bp.read32(ENUM_BASE + 0x04).unwrap();
    bp.write32(ENUM_BASE + 0xFC, 1).unwrap();
    assert_eq!(
        bp.card().batches,
        placed + 2,
        "one call each, no window writes"
    );
}

/// Regression: a read whose length was no whole word asked a 32-bit access for
/// part of one, as the check of the pinned image's last bytes did.
#[test]
fn bulk_ram_round_trips_across_windows_and_odd_lengths() {
    let (mut bp, _) = recognised(6);
    let image: alloc::vec::Vec<u8> = (0..100_003u32).map(|i| (i * 31 % 251) as u8).collect();
    let at = RAMBASE + 0x7FF0;
    bp.write_ram(at, &image).unwrap();
    let offset = (at - RAMBASE) as usize;
    assert_eq!(&bp.card().ram()[offset..offset + image.len()], &image[..]);
    let mut back = alloc::vec![0u8; image.len()];
    bp.read_ram(at, &mut back).unwrap();
    assert_eq!(back, image);
    assert_eq!(bp.card().ram()[offset + image.len()], 0, "padded to a word");
    assert_eq!(bp.write_ram(at + 1, &image), Err(Errno::OutOfRange));
    assert_eq!(bp.read_ram(at + 2, &mut back), Err(Errno::OutOfRange));
}

/// Regression: placing the window in a batch recorded it placed at once, so
/// a batch never run left the backplane believing the window had moved.
#[test]
fn a_batch_never_run_leaves_the_window_where_it_was() {
    let (mut bp, _) = recognised(6);
    bp.read32(RAMBASE).unwrap();
    assert_eq!(bp.card().f1(0x1000C), 0x00);
    let _ = bp.frame_batch().unwrap();
    bp.read32(ENUM_BASE).unwrap();
    assert_eq!(bp.card().f1(0x1000C), 0x18, "placed for the read");
}

#[test]
fn a_failed_call_forgets_where_the_window_is() {
    let mut bp = Backplane::new(Dongle::new(6));
    bp.read32(ENUM_BASE).unwrap();
    bp.card().fail_at = Some(0);
    assert!(bp.read32(ENUM_BASE + 4).is_err());
    bp.read32(ENUM_BASE).unwrap();
    assert_eq!(bp.card().f1(0x1000C), 0x18, "placed again");
}
