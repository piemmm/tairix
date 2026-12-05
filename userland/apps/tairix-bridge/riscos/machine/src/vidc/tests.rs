use super::*;

const RED: u32 = 0x00F;
const GREEN: u32 = 0x0F0;
const BLUE: u32 = 0xF00;

#[test]
fn a_colour_word_holds_four_bits_a_channel_and_supremacy_as_the_data_manual_lays_it_out() {
    assert_eq!(palette_word(RED), 0x0000_FF00);
    assert_eq!(palette_word(GREEN), 0x00FF_0000);
    assert_eq!(palette_word(BLUE), 0xFF00_0000);
    assert_eq!(palette_word(0x1_A53), 0xAA55_33FF, "each nibble repeated");
    for value in 0..=COLOUR_BITS {
        assert_eq!(colour_word(palette_word(value)), value, "{value:X}");
    }
    assert_eq!(colour_word(0x9876_5400), 0x975, "a channel's top four bits");
}

#[test]
fn a_register_changed_twice_in_a_frame_is_refused_and_one_written_alike_is_not() {
    let mut vidc = Vidc1::new();
    let five = Colour::logical(5).expect("a logical colour");
    assert!(vidc.write(five, RED, 0));
    assert!(vidc.write(five, RED, 0), "the same again changes nothing");
    assert!(!vidc.write(five, GREEN, 0), "a second change");
    assert!(
        vidc.write(Colour::logical(6).expect("a logical colour"), GREEN, 0),
        "another register"
    );
    assert!(vidc.write(Colour::BORDER, BLUE, 0));
    let taken = vidc.take();
    assert_eq!(
        taken[five.index()],
        Some(Pending {
            value: RED,
            drivers: 0
        }),
        "the refused change held nothing"
    );
    assert!(!vidc.waiting());
    assert!(vidc.write(five, GREEN, 0), "a new frame");
}

#[test]
fn a_first_write_that_changes_nothing_leaves_the_one_change_a_frame_allows() {
    let mut vidc = Vidc1::new();
    let mut shown = [None; COLOUR_REGISTERS];
    shown[Colour::BORDER.index()] = Some(palette_word(BLUE));
    vidc.begin(&shown, &[None; COLOUR_REGISTERS]);
    assert!(vidc.write(Colour::BORDER, BLUE, 3), "what it began with");
    assert!(vidc.write(Colour::BORDER, RED, 3), "the frame's one change");
    assert!(!vidc.write(Colour::BORDER, GREEN, 3), "and a second");
    assert!(vidc.waiting());
}

#[test]
fn a_register_the_drivers_set_since_is_followed_unless_the_program_wrote_it() {
    let mut vidc = Vidc1::new();
    let one = Colour::logical(1).expect("a logical colour");
    let two = Colour::logical(2).expect("a logical colour");
    assert!(vidc.write(two, BLUE, 0), "the program's own write");
    let mut shown = [None; COLOUR_REGISTERS];
    shown[one.index()] = Some(palette_word(RED));
    shown[two.index()] = Some(palette_word(RED));
    let mut set = [0; COLOUR_REGISTERS];
    set[one.index()] = 1;
    set[two.index()] = 1;
    vidc.follow(&shown, (&[0; COLOUR_REGISTERS], &set));
    assert!(
        vidc.write(one, RED, 1),
        "what the drivers set changes nothing"
    );
    assert!(vidc.write(one, GREEN, 1), "the frame's one change");
    assert!(
        !vidc.write(two, GREEN, 1),
        "a register the program wrote keeps what the frame began with"
    );
}

#[test]
fn a_register_no_colour_of_the_mode_reads_begins_as_last_written() {
    let mut vidc = Vidc1::new();
    let nine = Colour::logical(9).expect("a logical colour");
    let mut held = [None; COLOUR_REGISTERS];
    held[nine.index()] = Some(GREEN);
    vidc.begin(&[None; COLOUR_REGISTERS], &held);
    assert!(vidc.write(nine, GREEN, 0));
    assert!(vidc.write(nine, BLUE, 0), "green was no change");
    assert!(!vidc.write(nine, RED, 0));
}

#[test]
fn only_the_low_thirteen_bits_of_the_word_are_a_colour() {
    let mut vidc = Vidc1::new();
    let zero = Colour::logical(0).expect("a logical colour");
    assert!(vidc.write(zero, 0x0000_0123, 0));
    assert!(
        vidc.write(zero, 0x03FF_E123, 0),
        "the register bits and the unused ones aside, the same colour"
    );
    assert_eq!(vidc.take()[0].map(|pending| pending.value), Some(0x123));
}
