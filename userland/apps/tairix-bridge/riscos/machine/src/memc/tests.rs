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

#[test]
fn the_drivers_lay_the_buffer_over_screen_memory_and_start_where_the_screen_shown_does() {
    let memc = Memc::new();
    assert_eq!(
        memc.next(&counts(0, 0, 0), SCREEN),
        Video {
            start: 0,
            end: 0x2_7FF0,
            init: 0x1_4000,
            cursor: None,
        }
    );
}

#[test]
fn the_pointer_reads_the_sixteen_bytes_at_vend_then_goes_back_to_vstart() {
    let video = Video {
        start: 0x100,
        end: 0x1F0,
        init: 0x180,
        cursor: None,
    };
    assert_eq!(video.address(0), 0x180);
    assert_eq!(video.address(0x7F), 0x1FF, "the last byte at Vend");
    assert_eq!(video.address(0x80), 0x100, "then Vstart");
    assert_eq!(video.address(0x80 + 0x100), 0x100, "round again");
    assert_eq!(video.run_from(0), 0x80);
    assert_eq!(video.run_from(0x7F), 1);
    assert_eq!(video.run_from(0x80), 0x100);
}

#[test]
fn a_pointer_started_past_vend_climbs_round_the_dma_s_reach_to_it() {
    let video = Video {
        start: 0,
        end: 0x10,
        init: REACH - QUAD,
        cursor: None,
    };
    assert_eq!(video.address(0), REACH - QUAD);
    assert_eq!(video.run_from(0), QUAD, "to the top of the reach");
    assert_eq!(video.address(QUAD), 0, "the counter wraps");
    assert_eq!(video.address(3 * QUAD), 0, "Vend read, back to Vstart");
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
            start: 0,
            end: 0x3FF0,
            init: 0x2000,
            cursor: Some(0x4_0000),
        }
    );
    memc.frame(video);
    let banked = counts(5, 2, 7);
    assert_eq!(
        memc.next(&banked, SCREEN),
        Video {
            init: 0x1_4000,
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
        memc.next(&drivers, SCREEN).end,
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
