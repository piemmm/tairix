use super::*;

fn numbered(n: u32) -> Format {
    Format::numbered(tairix_vdu::mode::numbered(n).expect("a numbered mode"))
}

#[test]
fn a_numbered_mode_reads_as_its_table_and_the_current_screen_as_it_is() {
    let three = numbered(3);
    assert_eq!(three.var(var::SCREEN_SIZE), Some(40_960));
    assert_eq!(
        three.current_var(var::SCREEN_SIZE),
        Some(40_000),
        "the lines it shows"
    );
    assert_eq!(three.current_var(var::MODE_FLAGS), Some(0x20D));
    assert_eq!(three.var(var::MODE_FLAGS), Some(0x0D));
    let seven = numbered(7);
    assert_eq!(
        seven.current_var(var::SCREEN_SIZE),
        Some(320_000),
        "two frames"
    );
    assert_eq!(seven.current_var(var::MODE_FLAGS), Some(0x27));
    assert_eq!(numbered(25).current_var(var::MODE_FLAGS), Some(0x200));
    assert_eq!(numbered(28).var(var::MIN_SCREEN_BANKS), Some(0));
    assert_eq!(numbered(28).var(14), None);
}

#[test]
fn the_text_cell_follows_the_gap_double_and_teletext_flags() {
    let cell = |n| numbered(n).cell();
    assert_eq!(
        cell(12),
        Cell {
            size_x: 8,
            size_y: 8,
            space_y: 8
        }
    );
    assert_eq!(
        cell(3),
        Cell {
            size_x: 8,
            size_y: 8,
            space_y: 10
        }
    );
    assert_eq!(
        cell(7),
        Cell {
            size_x: 16,
            size_y: 16,
            space_y: 20
        }
    );
    assert_eq!(
        cell(23),
        Cell {
            size_x: 8,
            size_y: 16,
            space_y: 16
        }
    );
}

#[test]
fn a_selector_takes_a_standard_mode_s_variables_then_its_pairs() {
    // Eight bits without a full palette, as RISC OS 5.30 reads a selector of
    // 640 by 480 at eight bits naming no variables: ModeFlags 0, NColour 63.
    let plain = Format::selector(640, 480, 3, []).expect("described");
    assert_eq!(
        (0..VARIABLES)
            .map(|n| plain.var(n))
            .collect::<alloc::vec::Vec<_>>(),
        [0, 79, 59, 63, 1, 1, 640, 307_200, 0, 3, 3, 639, 479, 0]
            .map(Some)
            .to_vec()
    );
    let wide = Format::selector(640, 200, 2, [(var::N_COLOUR, 15), (var::SCR_B_ROW, 9)])
        .expect("described");
    assert_eq!(wide.y_eig(), 2, "a short screen's tall pixels");
    assert_eq!(wide.rows(), 10);
    assert_eq!(Format::selector(640, 480, 3, [(var::LOG2_BPP, 3)]), None);
    assert_eq!(Format::selector(640, 480, 3, [(13, 0)]), None);
    assert_eq!(Format::selector(640, 480, 6, []), None);
}

/// A line of a mode a selector describes takes whole words, so one an odd
/// number of pixels across starts each at a word as the hardware reads it.
#[test]
fn a_selector_s_lines_are_whole_words() {
    for (width, log2_bpp, bytes) in [
        (641, 0, 84),
        (641, 2, 324),
        (1366, 3, 1368),
        (801, 4, 1604),
        (801, 5, 3204),
        (800, 3, 800),
    ] {
        let format = Format::selector(width, 600, log2_bpp, []).expect("described");
        assert_eq!(format.line_length(), bytes, "{width} at {log2_bpp}");
        assert_eq!(format.screen_bytes(), bytes * 600);
    }
}

/// A program that makes one selector of another, its 256 colours left in
/// it, means the depth it asks for; a count no depth has means nothing.
#[test]
fn colours_that_are_another_depth_s_are_taken_for_the_depth_s_own() {
    let of_256 = [
        (var::MODE_FLAGS, Flags::FULL_PALETTE.bits()),
        (var::N_COLOUR, 255),
    ];
    for (log2_bpp, ncolour, flags) in [
        (0, 1, 0),
        (1, 3, 0),
        (2, 15, 0),
        (3, 255, Flags::FULL_PALETTE.bits()),
        (4, 0xFFFF, 0),
        (5, u32::MAX, 0),
    ] {
        let format = Format::selector(240, 352, log2_bpp, of_256).expect("described");
        assert_eq!(
            (format.ncolour(), format.flags()),
            (ncolour, flags),
            "{log2_bpp}"
        );
    }
    let kept = Format::selector(
        640,
        480,
        2,
        [
            (var::MODE_FLAGS, Flags::DOUBLE_VERTICAL.bits()),
            (var::N_COLOUR, 255),
        ],
    );
    assert_eq!(
        kept.map(|format| format.flags()),
        Some(Flags::DOUBLE_VERTICAL.bits()),
        "every other flag as given"
    );
    for nothing in [0, 2, 254, 256, 0x1_0000] {
        assert_eq!(
            Format::selector(640, 480, 2, [(var::N_COLOUR, nothing)]),
            None,
            "{nothing:#x}"
        );
    }
}
