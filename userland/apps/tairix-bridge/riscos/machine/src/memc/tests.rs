use alloc::vec;

use super::*;
use tairix_riscos_vdu::hardware::COLOUR_REGISTERS;

const fn counts(placed: u32, laid_out: u32, pointer: u32) -> Counts {
    Counts {
        placed,
        laid_out,
        pointer,
        colours: [0; COLOUR_REGISTERS],
    }
}

const SCREEN: Placed = Placed {
    size: 0x2_8000,
    start: 0x1_4000,
};

/// Buffers of every shape: the drivers' own; one whose pointer starts past
/// `end`; one whose span wraps the reach; one shorter than a line; one the
/// whole reach; one made from addresses between sixteen-byte units; and two
/// holding what no register could, the first the latch a display start
/// eight bytes short of screen memory's end once gave.
fn shapes() -> [Buffer; 8] {
    [
        Buffer::new(0, 0x2_7FF0, 0x1_4000),
        Buffer::new(0, 0x10, REACH - QUAD),
        Buffer::new(0x7_F000, 0xFF0, 0x7_F800),
        Buffer::new(0x2000, 0x2010, 0x1000),
        Buffer::new(0x100, 0xF0, 0x100),
        Buffer::new(0x1235, 0x2347, 0x1FFF),
        Buffer {
            start: 0,
            end: 0x7_7FF0,
            init: 0x7_7FF8,
        },
        Buffer {
            start: 9,
            end: 0x7_FFFF,
            init: u32::MAX,
        },
    ]
}

#[test]
fn the_drivers_lay_the_buffer_over_screen_memory_and_start_where_the_screen_shown_does() {
    let memc = Memc::new();
    assert_eq!(
        memc.next(&counts(0, 0, 0), SCREEN),
        Video {
            buffer: Buffer {
                start: 0,
                end: 0x2_7FF0,
                init: 0x1_4000,
            },
            cursor: None,
        }
    );
}

#[test]
fn the_video_pointer_starts_at_the_sixteen_bytes_an_unaligned_display_start_lies_in() {
    let near_the_end = Placed {
        size: 0x7_8000,
        start: 0x7_7FF8,
    };
    let buffer = Memc::new().next(&counts(0, 0, 0), near_the_end).buffer;
    assert_eq!(
        buffer,
        Buffer {
            start: 0,
            end: 0x7_7FF0,
            init: 0x7_7FF0,
        }
    );
    assert_eq!(buffer.address(0x10), 0, "Vend's sixteen read, then Vstart");
    assert_eq!(buffer.run_from(0x10), 0x7_8000, "the whole buffer");
}

#[test]
fn the_pointer_reads_the_sixteen_bytes_at_vend_then_goes_back_to_vstart() {
    let buffer = Buffer::new(0x100, 0x1F0, 0x180);
    assert_eq!(buffer.address(0), 0x180);
    assert_eq!(buffer.address(0x7F), 0x1FF, "the last byte at Vend");
    assert_eq!(buffer.address(0x80), 0x100, "then Vstart");
    assert_eq!(buffer.address(0x80 + 0x100), 0x100, "round again");
    assert_eq!(buffer.run_from(0), 0x80);
    assert_eq!(buffer.run_from(0x7F), 1);
    assert_eq!(buffer.run_from(0x80), 0x100);
}

#[test]
fn a_pointer_started_past_vend_climbs_round_the_dma_s_reach_to_it() {
    let buffer = Buffer::new(0, 0x10, REACH - QUAD);
    assert_eq!(buffer.address(0), REACH - QUAD);
    assert_eq!(buffer.run_from(0), QUAD, "to the top of the reach");
    assert_eq!(buffer.address(QUAD), 0, "the counter wraps");
    assert_eq!(buffer.address(3 * QUAD), 0, "Vend read, back to Vstart");
}

#[test]
fn every_offset_lies_within_the_reach_and_starts_a_run_of_bytes_one_after_another() {
    let offsets = (0..0x9_0000)
        .step_by(7)
        .chain(0x8000..0x8010)
        .chain(0x7_FFF0..0x8_0020);
    for buffer in shapes() {
        for offset in offsets.clone() {
            let at = buffer.address(offset);
            let run = buffer.run_from(offset);
            assert!(at < REACH, "{buffer:X?} &{offset:X}: &{at:X}");
            assert!(run >= 1, "{buffer:X?} &{offset:X}");
            for k in [run / 2, run - 1] {
                assert_eq!(
                    buffer.address(offset + k),
                    at + k,
                    "{buffer:X?} &{offset:X} + {k}"
                );
            }
        }
    }
}

#[test]
fn the_runs_read_from_a_range_are_those_of_the_lines_reading_it() {
    let ranges = [
        0x1000..0x1100,
        0x1_3F00..0x1_4000,
        0x7_F000..REACH,
        0..0x10,
        0x2000..0x2010,
        0x2_8000..REACH,
    ];
    for buffer in shapes() {
        for (height, line) in [(256, 320), (32, 40), (8, 4096)] {
            let total = height * line;
            for range in &ranges {
                let mut read = vec![false; height as usize];
                for offset in 0..total {
                    if range.contains(&buffer.address(offset)) {
                        read[(offset / line) as usize] = true;
                    }
                }
                let mut handed = vec![false; height as usize];
                buffer.readings(range, total, line, &mut |run| {
                    assert!(run.start < run.end && run.end <= total, "{run:X?}");
                    for row in run.start / line..=(run.end - 1) / line {
                        handed[row as usize] = true;
                    }
                });
                assert_eq!(handed, read, "{buffer:X?} {range:X?} {line}");
            }
        }
    }
}

#[test]
fn a_program_s_registers_stand_until_the_drivers_set_them_again() {
    let mut memc = Memc::new();
    let drivers = counts(4, 2, 7);
    assert!(memc.write(Register::Vinit, 0x2000, &drivers));
    assert!(memc.write(Register::Vend, 0x3FF0, &drivers));
    assert!(memc.write(Register::Cinit, 0x4_0000, &drivers));
    let video = memc.next(&drivers, SCREEN);
    assert_eq!(
        video,
        Video {
            buffer: Buffer {
                start: 0,
                end: 0x3FF0,
                init: 0x2000,
            },
            cursor: Some(0x4_0000),
        }
    );
    memc.frame(video);
    let banked = counts(5, 2, 7);
    assert_eq!(
        memc.next(&banked, SCREEN),
        Video {
            buffer: Buffer {
                init: 0x1_4000,
                ..video.buffer
            },
            ..video
        },
        "a bank chosen sets Vinit, not the buffer"
    );
    let moded = counts(6, 3, 8);
    assert_eq!(
        memc.next(&moded, SCREEN),
        memc.next(&counts(0, 0, 0), SCREEN),
        "a mode change sets them all, and the pointer chosen sets Cinit"
    );
}

#[test]
fn vstart_or_vend_changed_twice_in_a_frame_is_refused_and_vinit_is_not() {
    let mut memc = Memc::new();
    let drivers = counts(0, 0, 0);
    memc.frame(memc.next(&drivers, SCREEN));
    assert!(memc.write(Register::Vend, 0x1_0000, &drivers));
    assert!(
        memc.write(Register::Vend, 0x1_0000, &drivers),
        "the same again"
    );
    assert!(
        !memc.write(Register::Vend, 0x2_0000, &drivers),
        "a second change"
    );
    assert_eq!(
        memc.next(&drivers, SCREEN).buffer.end,
        0x1_0000,
        "the refusal wrote nothing"
    );
    assert!(
        memc.write(Register::Vstart, 0, &drivers),
        "what it began with"
    );
    assert!(
        memc.write(Register::Vstart, 0x800, &drivers),
        "the one change"
    );
    for address in [0x100, 0x200, 0x300] {
        assert!(
            memc.write(Register::Vinit, address, &drivers),
            "loaded at the sync"
        );
    }
    memc.frame(memc.next(&drivers, SCREEN));
    assert!(
        memc.write(Register::Vend, 0x2_0000, &drivers),
        "a new frame"
    );
    assert_eq!(memc.cursor_writes(), 0);
}

#[test]
fn vstart_and_vend_the_drivers_lay_out_anew_are_followed_unless_the_program_wrote_them() {
    let mut memc = Memc::new();
    let drivers = counts(0, 0, 0);
    memc.frame(memc.next(&drivers, SCREEN));
    assert!(
        memc.write(Register::Vstart, 0x800, &drivers),
        "the program's one change"
    );
    let grown = Placed {
        size: SCREEN.size + 0x1000,
        ..SCREEN
    };
    let laid_out = counts(1, 1, 0);
    memc.follow(memc.next(&laid_out, grown));
    let end = grown.size - QUAD;
    assert!(
        memc.write(Register::Vend, end, &laid_out),
        "what the drivers set changes nothing"
    );
    assert!(
        memc.write(Register::Vend, end - QUAD, &laid_out),
        "the frame's one change"
    );
    assert!(
        !memc.write(Register::Vstart, 0x1000, &laid_out),
        "a register the program wrote keeps what the frame began with"
    );
}
