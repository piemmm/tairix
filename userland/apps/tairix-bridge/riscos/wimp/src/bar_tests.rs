use super::*;

/// The probed machine's screen: 640 by 480 at two OS units a pixel.
fn screen() -> DesktopScreen {
    DesktopScreen {
        width: 640,
        height: 480,
        ..DesktopScreen::REFERENCE
    }
}

fn icon(width: i32, y0: i32, y1: i32) -> Icon {
    Icon {
        bbox: Rect::new(0, y0, width, y1),
        flags: 0x3002,
        data: [0; 3],
    }
}

/// An icon `width` across and 68 up made at the place window word `window`
/// and R0 `r0` name, for task `owner`.
fn made_for(bar: &mut IconBar, owner: u32, window: i32, r0: i32, width: i32) -> u32 {
    let place = Place::of(window.cast_unsigned(), r0.cast_unsigned()).expect("a place");
    bar.create(icon(width, 0, 68), owner, place)
        .unwrap_or_else(|_| panic!("made at {window}, {r0}"))
}

fn made(bar: &mut IconBar, window: i32, r0: i32) -> u32 {
    made_for(bar, 1, window, r0, 68)
}

/// Where icon `n` stands across the bar.
fn across(bar: &IconBar, n: u32) -> (i32, i32) {
    let bbox = bar.get(n).expect("an icon").icon.bbox;
    (bbox.x0, bbox.x1)
}

/// The icons the probed machine's ROM put on the bar, stood where it stood
/// them by priorities ranked as theirs were, number 0 free as it was there:
/// four on the left, two on the right. Their numbers, 1 to 6.
fn rom(bar: &mut IconBar) -> [u32; 6] {
    let first = bar
        .create(icon(68, 0, 68), 0, Place::of(u32::MAX, 0).expect("-1"))
        .unwrap_or_else(|_| panic!("made"));
    let mut put = |window: i32, priority: u32, width: i32, y: (i32, i32)| {
        let place = Place::of(window.cast_unsigned(), priority).expect("a place");
        bar.create(icon(width, y.0, y.1), 0, place)
            .unwrap_or_else(|_| panic!("made"))
    };
    let made = [
        put(-7, 0x7000_0000, 84, (-8, 70)),
        put(-7, 0x6000_0000, 68, (0, 68)),
        put(-5, 0x5000_0000, 66, (-16, 88)),
        put(-5, 0x4000_0000, 72, (-16, 88)),
        put(-5, 0x7000_0000, 68, (-16, 88)),
        put(-5, 0x6000_0000, 104, (-16, 88)),
    ];
    bar.delete(first);
    made
}

#[test]
fn the_rom_s_icons_stand_where_genuine_risc_os_5_30_stood_them() {
    let mut bar = IconBar::new(&screen());
    let [h1, h2, h3, h4, h5, h6] = rom(&mut bar);
    assert_eq!([h1, h6], [1, 6]);
    let boxes = [h1, h2, h3, h4, h5, h6].map(|n| bar.get(n).expect("an icon").icon.bbox);
    assert_eq!(
        boxes,
        [
            Rect::new(1176, -8, 1260, 70),
            Rect::new(1092, 0, 1160, 68),
            Rect::new(220, -16, 286, 88),
            Rect::new(302, -16, 374, 88),
            Rect::new(16, -16, 84, 88),
            Rect::new(100, -16, 204, 88),
        ],
        "each side from its end, 16 apart, each box's width and height kept"
    );
}

/// Probe 170's run on genuine RISC OS 5.30, every box it read back.
#[test]
fn icons_go_by_neighbour_and_priority_and_a_growing_side_spills_away() {
    let mut bar = IconBar::new(&screen());
    let [h1, h2, h3, h4, h5, h6] = rom(&mut bar);
    let icon_a = made(&mut bar, -1, 0);
    let icon_b = made(&mut bar, -1, 0);
    let icon_c = made(&mut bar, -1, 0);
    assert_eq!(
        [icon_a, icon_b, icon_c].map(|n| across(&bar, n)),
        [(1008, 1076), (924, 992), (840, 908)],
        "the right side's newest at its left end"
    );
    bar.delete(icon_b);
    assert_eq!(
        [icon_a, icon_c].map(|n| across(&bar, n)),
        [(1008, 1076), (924, 992)],
        "closed up at once"
    );
    let icon_d = made(&mut bar, -3, icon_a.cast_signed());
    assert_eq!(across(&bar, icon_d), (924, 992), "left of a");
    let icon_e = made(&mut bar, -4, icon_a.cast_signed());
    assert_eq!(across(&bar, icon_e), (1008, 1076), "right of a");
    let icon_f = made(&mut bar, -5, 0x1000_0000);
    assert_eq!(across(&bar, icon_f), (390, 458));
    let icon_g = made(&mut bar, -6, 0x1000_0000);
    assert_eq!(across(&bar, icon_g), (474, 542));
    let icon_h = made(&mut bar, -7, 0x1000_0000);
    assert_eq!(across(&bar, icon_h), (1008, 1076));
    let icon_i = made(&mut bar, -8, 0x1000_0000);
    assert_eq!(
        across(&bar, icon_i),
        (1026, 1094),
        "the right side spills right"
    );
    let icon_j = made(&mut bar, -5, 0);
    assert_eq!(
        across(&bar, icon_j),
        (474, 542),
        "the left side spills left"
    );
    let icon_k = made(&mut bar, -8, -0x1000_0000);
    assert_eq!(across(&bar, icon_k), (606, 674));
    let all = [
        icon_d, h1, h2, h3, h4, h5, h6, icon_a, icon_e, icon_c, icon_f, icon_g, icon_h, icon_i,
        icon_j, icon_k,
    ];
    assert_eq!(
        all.map(|n| across(&bar, n)),
        [
            (774, 842),
            (1278, 1362),
            (1194, 1262),
            (136, 202),
            (218, 290),
            (-68, 0),
            (16, 120),
            (858, 926),
            (942, 1010),
            (690, 758),
            (306, 374),
            (390, 458),
            (1026, 1094),
            (1110, 1178),
            (474, 542),
            (606, 674),
        ]
    );
    assert_eq!(
        bar.extent(),
        Rect::new(-84, WORK_BOTTOM, 1378, WORK_TOP),
        "across every icon"
    );
}

/// Probe 173's run on genuine RISC OS 5.30.
#[test]
fn an_icon_beside_another_takes_its_priority_and_minus_one_takes_none() {
    let mut bar = IconBar::new(&screen());
    rom(&mut bar);
    let icon_a = made(&mut bar, -1, 0);
    let icon_x = made(&mut bar, -1, 0x1000_0000);
    assert_eq!(
        [icon_a, icon_x].map(|n| across(&bar, n)),
        [(1008, 1076), (924, 992)],
        "-1 places by no priority"
    );
    let icon_y = made(&mut bar, -7, 1);
    assert_eq!(
        [icon_y, icon_a, icon_x].map(|n| across(&bar, n)),
        [(1008, 1076), (924, 992), (840, 908)],
        "x was given priority 0, not R0"
    );
    let icon_p = made(&mut bar, -7, 0x100);
    let icon_d = made(&mut bar, -4, icon_p.cast_signed());
    let icon_q = made(&mut bar, -8, 0x80);
    assert_eq!(
        [icon_p, icon_d, icon_q].map(|n| across(&bar, n)),
        [(924, 992), (1008, 1076), (840, 908)],
        "q passed d, so d took p's priority"
    );
    let icon_e = made(&mut bar, -3, icon_p.cast_signed());
    let icon_r = made(&mut bar, -7, 0x80);
    assert_eq!(
        [icon_e, icon_r, icon_p, icon_y, icon_a, icon_x].map(|n| across(&bar, n)),
        [
            (858, 926),
            (690, 758),
            (942, 1010),
            (606, 674),
            (522, 590),
            (438, 506)
        ]
    );
    bar.delete(icon_a);
    let icon_b = made(&mut bar, -2, 0);
    assert_eq!(
        across(&bar, icon_b),
        (372, 440),
        "the left side spills left"
    );
}

/// Probe 172's run on genuine RISC OS 5.30.
#[test]
fn a_resized_icon_stands_as_given_until_the_bar_is_next_laid_out() {
    let mut bar = IconBar::new(&screen());
    rom(&mut bar);
    let a = made(&mut bar, -1, 0);
    let b = made(&mut bar, -1, 0);
    bar.resize(a, Rect::new(0, 0, 100, 68));
    assert_eq!(bar.get(a).expect("a").icon.bbox, Rect::new(0, 0, 100, 68));
    let c = made(&mut bar, -1, 0);
    assert_eq!(
        [a, b, c].map(|n| across(&bar, n)),
        [(976, 1076), (892, 960), (808, 876)],
        "laid out again at its new width"
    );
    bar.delete(c);
    assert_eq!([a, b].map(|n| across(&bar, n)), [(976, 1076), (892, 960)]);
}

#[test]
fn a_place_beside_no_icon_is_refused() {
    let mut bar = IconBar::new(&screen());
    let a = made(&mut bar, -1, 0);
    let beside = |of| Place::Beside { of, after: false };
    assert!(matches!(
        bar.create(icon(68, 0, 68), 1, beside(999)),
        Err(Refused::NoIcon)
    ));
    bar.delete(a);
    assert!(matches!(
        bar.create(icon(68, 0, 68), 1, beside(a)),
        Err(Refused::NoIcon)
    ));
}

#[test]
fn the_lowest_free_number_is_taken() {
    let mut bar = IconBar::new(&screen());
    let first: Vec<u32> = (0..3).map(|_| made(&mut bar, -1, 0)).collect();
    assert_eq!(first, [0, 1, 2]);
    bar.delete(1);
    bar.delete(0);
    let again: Vec<u32> = (0..3).map(|_| made(&mut bar, -2, 0)).collect();
    assert_eq!(again, [0, 1, 3]);
}

#[test]
fn deleted_icons_keep_their_blocks_until_none_follows() {
    let mut bar = IconBar::new(&screen());
    let three: Vec<u32> = (0..3).map(|_| made(&mut bar, -1, 0)).collect();
    bar.delete(three[1]);
    let block = bar.block(three[1]).expect("its block kept");
    assert!(block.deleted());
    assert!(bar.get(three[1]).is_none());
    assert_eq!(bar.icons.len(), 3, "a gap kept");
    bar.delete(three[2]);
    assert_eq!(bar.icons.len(), 1, "the trailing deleted gone");
}

#[test]
fn a_task_s_icons_go_with_it_and_the_rest_close_up() {
    let mut bar = IconBar::new(&screen());
    let mine = made_for(&mut bar, 1, -1, 0, 68);
    let theirs = made_for(&mut bar, 2, -1, 0, 68);
    let left = made_for(&mut bar, 2, -2, 0, 68);
    assert_eq!(bar.owned_by(2).collect::<Vec<_>>(), [theirs, left]);
    bar.remove_owned(1);
    assert!(bar.get(mine).is_none());
    assert_eq!(across(&bar, theirs), (1192, 1260), "closed up");
    assert_eq!(across(&bar, left), (16, 84));
    assert_eq!(bar.owned_by(1).count(), 0);
}

#[test]
fn the_bar_is_laid_out_again_at_a_new_screen_width() {
    let mut bar = IconBar::new(&screen());
    let [h1, h2, ..] = rom(&mut bar);
    let a = made(&mut bar, -1, 0);
    assert_eq!(bar.extent(), Rect::new(0, WORK_BOTTOM, 1276, WORK_TOP));
    bar.follow(&DesktopScreen {
        width: 800,
        ..screen()
    });
    assert_eq!(
        [h1, h2, a].map(|n| across(&bar, n)),
        [(1496, 1580), (1412, 1480), (1328, 1396)]
    );
}

#[test]
fn the_widest_icons_hold_their_places_within_the_coordinate_bound() {
    let mut bar = IconBar::new(&screen());
    let wide = |bar: &mut IconBar| {
        let place = Place::of(u32::MAX, 0).expect("-1");
        bar.create(icon(COORD_MOST, 0, 68), 1, place)
            .unwrap_or_else(|_| panic!("made"))
    };
    let first = wide(&mut bar);
    let second = wide(&mut bar);
    let left = made(&mut bar, -2, 0);
    for n in [first, second, left] {
        let (x0, x1) = across(&bar, n);
        assert!(
            x0.abs() <= COORD_MOST && x1.abs() <= COORD_MOST,
            "{n}: {x0}, {x1}"
        );
    }
}
