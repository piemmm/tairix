//! `Wimp_DragBox`, held to what genuine RISC OS 5.30 was probed giving it on
//! a desktop 640 pixels by 480: where the pointer is kept and where each kind
//! of box is let go; what is told of the pointer and its clicks meanwhile;
//! windows moved, resized and scrolled; and the routines that draw a box.
//! What the desktop is told of a drag is what it began with, and what it
//! gives back is the pointer past the window, over whatever of the session's
//! it is.

mod common;

use common::dragging::{
    block, pixel, window, Look, Probe, Shown, Spot, Told, ACROSS, AT, BOX, CLICK, DOWN, DRAG,
    DRAWN, DRAWN_ON, DRAWN_PULLED, DRAWN_PULLED_ON, FIXED, HELD, MOVE, NOTED, PARENT, POINT,
    PULLED, SCROLL, SINGLE, SIZE, TEXT, TITLED, WINDOW,
};
use common::{bar_icon, basic, initialise, input, logged, logger, swi, BLOCK, TASK};
use tairix_riscos_kernel::desktop::wimp::handle::{BAR_LEFT, BAR_RIGHT, NONE};
use tairix_riscos_kernel::desktop::wimp::window::NEW_FORMAT;
use tairix_riscos_kernel::desktop::Under;
use tairix_riscos_kernel::input::buttons::{ADJUST, MENU, SELECT};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::os::{Ended, Outcome};
use tairix_riscos_kernel::swi::wimp;

/// A drag probed: its box within its parent, and where each place the user
/// took the pointer to, of [`TAKEN`], left it and let the box go.
struct Probed {
    what: &'static str,
    kind: u32,
    at: Spot,
    rect: [i32; 4],
    parent: [i32; 4],
    let_go: [(Spot, [i32; 4]); 5],
}

/// How far the probes took the pointer.
const TAKEN: [Spot; 5] = [
    (0, 0),
    (100, 60),
    (-4000, -4000),
    (6000, 6000),
    (6000, -4000),
];

const BOXES: [Probed; 14] = [
    Probed {
        what: "box inside parent",
        kind: 5,
        at: (400, 400),
        rect: [380, 390, 480, 450],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [380, 390, 480, 450]),
            ((500, 460), [480, 450, 580, 510]),
            ((220, 210), [200, 200, 300, 260]),
            ((721, 651), [700, 640, 800, 700]),
            ((721, 210), [700, 200, 800, 260]),
        ],
    },
    Probed {
        what: "pointer outside the box",
        kind: 5,
        at: (400, 400),
        rect: [500, 500, 560, 540],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [500, 500, 560, 540]),
            ((500, 460), [600, 560, 660, 600]),
            ((100, 100), [200, 200, 260, 240]),
            ((641, 561), [740, 660, 800, 700]),
            ((641, 100), [740, 200, 800, 240]),
        ],
    },
    Probed {
        what: "inverted box",
        kind: 5,
        at: (400, 400),
        rect: [380, 450, 480, 390],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [380, 450, 480, 390]),
            ((500, 460), [480, 510, 580, 450]),
            ((220, 150), [200, 200, 300, 140]),
            ((721, 711), [700, 760, 800, 700]),
            ((721, 150), [700, 200, 800, 140]),
        ],
    },
    Probed {
        what: "inverted across",
        kind: 5,
        at: (400, 400),
        rect: [480, 390, 380, 450],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [480, 390, 380, 450]),
            ((500, 460), [580, 450, 480, 510]),
            ((120, 210), [200, 200, 100, 260]),
            ((821, 651), [900, 640, 800, 700]),
            ((821, 210), [900, 200, 800, 260]),
        ],
    },
    Probed {
        what: "box larger than parent",
        kind: 5,
        at: (400, 400),
        rect: [300, 300, 900, 800],
        parent: [350, 350, 600, 600],
        let_go: [
            ((400, 400), [300, 300, 900, 800]),
            ((500, 460), [400, 360, 1000, 860]),
            ((0, 0), [-100, -100, 500, 400]),
            ((1279, 959), [1178, 858, 1778, 1358]),
            ((1279, 0), [1178, -100, 1778, 400]),
        ],
    },
    Probed {
        what: "box beyond parent",
        kind: 5,
        at: (400, 400),
        rect: [100, 100, 200, 200],
        parent: [300, 300, 800, 700],
        let_go: [
            ((600, 600), [300, 300, 400, 400]),
            ((700, 660), [400, 360, 500, 460]),
            ((600, 600), [300, 300, 400, 400]),
            ((1001, 901), [700, 600, 800, 700]),
            ((1001, 600), [700, 300, 800, 400]),
        ],
    },
    Probed {
        what: "odd places",
        kind: 5,
        at: (401, 403),
        rect: [381, 391, 480, 451],
        parent: [201, 201, 801, 701],
        let_go: [
            ((401, 403), [381, 391, 480, 451]),
            ((501, 463), [481, 451, 580, 511]),
            ((220, 212), [201, 201, 300, 261]),
            ((722, 653), [703, 641, 802, 701]),
            ((722, 212), [703, 201, 802, 261]),
        ],
    },
    Probed {
        what: "box from pointer",
        kind: 6,
        at: (400, 400),
        rect: [400, 400, 400, 400],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [400, 400, 400, 400]),
            ((500, 460), [400, 460, 500, 400]),
            ((200, 200), [400, 200, 200, 400]),
            ((801, 701), [400, 700, 800, 400]),
            ((801, 200), [400, 200, 800, 400]),
        ],
    },
    Probed {
        what: "box",
        kind: 6,
        at: (400, 400),
        rect: [350, 350, 450, 450],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [350, 350, 450, 450]),
            ((500, 460), [350, 410, 550, 450]),
            ((250, 250), [350, 200, 300, 450]),
            ((751, 651), [350, 600, 800, 450]),
            ((751, 250), [350, 200, 800, 450]),
        ],
    },
    Probed {
        what: "swapped x",
        kind: 6,
        at: (400, 400),
        rect: [450, 350, 350, 450],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [450, 350, 350, 450]),
            ((500, 460), [450, 410, 450, 450]),
            ((150, 250), [450, 200, 100, 450]),
            ((851, 651), [450, 600, 800, 450]),
            ((851, 250), [450, 200, 800, 450]),
        ],
    },
    Probed {
        what: "swapped y",
        kind: 6,
        at: (400, 400),
        rect: [350, 450, 450, 350],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [350, 450, 450, 350]),
            ((500, 460), [350, 510, 550, 350]),
            ((250, 150), [350, 200, 300, 350]),
            ((751, 751), [350, 800, 800, 350]),
            ((751, 150), [350, 200, 800, 350]),
        ],
    },
    Probed {
        what: "swapped both",
        kind: 6,
        at: (400, 400),
        rect: [450, 450, 350, 350],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [450, 450, 350, 350]),
            ((500, 460), [450, 510, 450, 350]),
            ((150, 150), [450, 200, 100, 350]),
            ((851, 751), [450, 800, 800, 350]),
            ((851, 150), [450, 200, 800, 350]),
        ],
    },
    Probed {
        what: "point",
        kind: 7,
        at: (400, 400),
        rect: [350, 350, 450, 450],
        parent: [200, 200, 800, 700],
        let_go: [
            ((400, 400), [400, 400, 400, 400]),
            ((500, 460), [500, 460, 500, 460]),
            ((200, 200), [200, 200, 200, 200]),
            ((801, 701), [800, 700, 800, 700]),
            ((801, 200), [800, 200, 800, 200]),
        ],
    },
    Probed {
        what: "pointer outside parent",
        kind: 7,
        at: (400, 400),
        rect: [350, 350, 450, 450],
        parent: [500, 500, 800, 700],
        let_go: [
            ((500, 500), [500, 500, 500, 500]),
            ((600, 560), [600, 560, 600, 560]),
            ((500, 500), [500, 500, 500, 500]),
            ((801, 701), [800, 700, 800, 700]),
            ((801, 500), [800, 500, 800, 500]),
        ],
    },
];

#[test]
fn each_box_is_let_go_where_genuine_risc_os_lets_it_go() {
    for probed in &BOXES {
        for (by, (left, let_go)) in TAKEN.into_iter().zip(probed.let_go) {
            let what = format!("{} {}, taken {by:?}", probed.kind, probed.what);
            let mut p = Probe::new();
            p.over(probed.at, SELECT);
            p.told();
            p.drag(probed.kind, probed.rect, probed.parent);
            assert_eq!(p.told(), [Told::Left(p.window)], "{what}");
            // The probes' mouse went on from where its pointer was kept.
            let (from, _) = p.mouse();
            let mut to = (from.0 + by.0, from.1 + by.1);
            if p.shown().expect("told").bounds.is_none() {
                // Kept nowhere, it goes no further than the screen.
                to = (to.0.clamp(0, 1279), to.1.clamp(0, 959));
            }
            p.drags(to, SELECT);
            // The desktop has the pointer in whole pixels.
            let whole = |(x, y): Spot| (x & !1, y & !1);
            let (at, buttons) = p.mouse();
            assert_eq!((whole(at), buttons), (whole(left), SELECT), "{what}");
            assert_eq!(p.told(), [], "{what}: nothing until it is let go");
            p.drags(to, 0);
            assert_eq!(p.told().first(), Some(&Told::Dragged(let_go)), "{what}");
            assert_eq!(p.shown(), None, "{what}: over");
        }
    }
}

#[test]
fn the_desktop_is_told_a_drag_as_it_began() {
    let band = |kind| (kind, Look::Band);
    for ((kind, look), pulled, bounds) in [
        (band(FIXED), false, Some(HELD)),
        (band(PULLED), true, Some(HELD)),
        ((POINT, Look::Unseen), false, Some([200, 200, 801, 701])),
        ((MOVE, Look::Unseen), false, Some([0, 0, 1279, 959])),
    ] {
        let mut p = Probe::new();
        p.press();
        assert_eq!(p.shown(), None);
        p.drag(kind, BOX, PARENT);
        let expected = Shown {
            bounds,
            corners: [(380, 450), (480, 390)],
            pulled,
            look,
        };
        assert_eq!(p.shown(), Some(expected), "type {kind}");
        // Moved, it is told as it was: the desktop follows the pointer.
        p.drags((500, 460), SELECT);
        p.told();
        if kind != MOVE {
            assert_eq!(p.shown(), Some(expected), "type {kind}");
        }
    }
    let mut p = Probe::new();
    p.press();
    p.drag(FIXED, [300, 300, 900, 800], [350, 350, 600, 600]);
    let shown = p.shown().expect("told");
    assert_eq!(
        shown.bounds, None,
        "larger than its parent, it keeps the pointer nowhere"
    );
    assert_eq!(shown.corners, [(300, 800), (900, 300)]);
    p.drag(FIXED, [480, 450, 380, 390], PARENT);
    let shown = p.shown().expect("told");
    assert_eq!(shown.corners, [(480, 390), (380, 450)], "as it is turned");
}

/// What each button type of a work area gives of a press, of a drag begun
/// from it and of its release, let go at once or held on to.
#[test]
fn a_press_s_reports_stand_about_its_drag_s_as_genuine_risc_os_gives_them() {
    let clicked = |buttons| Told::Click(AT, buttons);
    let (click, single) = (clicked(SELECT), clicked(SELECT * SINGLE));
    for (kind, before, after) in [
        (0, None, None),
        (3, Some(click), None),
        (4, None, Some(click)),
        (5, None, None),
        (6, Some(click), None),
        (7, None, Some(click)),
        (8, None, None),
        (9, Some(click), None),
        (10, Some(single), None),
        (11, Some(click), None),
        (14, Some(click), None),
        (15, Some(single), None),
    ] {
        for held in [0, 400] {
            let mut p = Probe::of(WINDOW, TITLED, kind);
            let window = p.window;
            let mut told = p.press();
            told.retain(|&told| told != Told::Caret);
            assert_eq!(told, Vec::from_iter(before), "type {kind}");
            p.drag(FIXED, BOX, PARENT);
            assert_eq!(p.told(), [Told::Left(window)], "type {kind}");
            p.s.pass_time(held);
            assert_eq!(p.told(), [], "type {kind}: held still");
            p.drags(AT, 0);
            let mut expected = vec![Told::Dragged(BOX), Told::Came(window)];
            expected.extend(after);
            assert_eq!(p.told(), expected, "type {kind}, held {held} cs");
        }
    }
}

#[test]
fn a_drag_no_button_holds_is_over_at_the_next_poll() {
    let mut p = Probe::new();
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.shown(), None, "no press for the desktop to follow it by");
    assert_eq!(p.told(), [Told::Dragged(BOX)]);
    // As one begun once the button is let go, before its task polls.
    p.press();
    p.over((420, 420), 0);
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.told(), [Told::Dragged([400, 410, 500, 470])]);
    assert_eq!(p.info(), ((420, 420), 0, p.window, NONE));
}

#[test]
fn a_drag_cancelled_gives_no_box_and_the_pointer_comes_back() {
    let mut p = Probe::new();
    let window = p.window;
    p.press();
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.told(), [Told::Left(window)]);
    p.cancel();
    assert_eq!(p.shown(), None);
    assert_eq!(p.told(), [Told::Came(window)]);
    assert_eq!(p.info(), (AT, SELECT, window, NONE));
    p.drags(AT, 0);
    assert_eq!(p.told(), [], "its button let go is nothing's");
    p.cancel();
    assert_eq!(p.told(), [], "nor is there anything to cancel");
    // Cancelled before a poll has seen it, nobody was told of it.
    p.press();
    p.drag(FIXED, BOX, PARENT);
    p.cancel();
    assert_eq!(p.told(), []);
}

#[test]
fn a_drag_takes_the_place_of_the_one_before_it_the_pointer_still_gone() {
    let mut p = Probe::new();
    let window = p.window;
    p.press();
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.told(), [Told::Left(window)]);
    p.drag(PULLED, BOX, [300, 300, 800, 700]);
    assert_eq!(
        p.shown().expect("told").bounds,
        Some([320, 310, 721, 651]),
        "the second's"
    );
    assert_eq!(p.told(), []);
    p.drags((420, 420), SELECT);
    p.drags((420, 420), 0);
    assert_eq!(
        p.told(),
        [Told::Dragged([380, 410, 500, 450]), Told::Came(window)]
    );
}

/// A drag lasts until no button is held, whichever began it, and what is
/// pressed meanwhile is no click.
#[test]
fn a_drag_lasts_while_any_button_is_held() {
    let mut p = Probe::new();
    let window = p.window;
    p.press();
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.told(), [Told::Left(window)]);
    p.drags(AT, SELECT | ADJUST);
    assert_eq!((p.told(), p.info().1), (vec![], SELECT | ADJUST));
    p.drags(AT, ADJUST);
    assert_eq!((p.told(), p.info().1), (vec![], ADJUST));
    p.drags((420, 420), ADJUST);
    p.drags((420, 420), 0);
    let moved = [Told::Dragged([400, 410, 500, 470]), Told::Came(window)];
    assert_eq!(p.told(), moved);

    p.over(AT, 0);
    p.over(AT, MENU);
    assert_eq!(p.told(), [Told::Click(AT, MENU)], "Menu may hold one");
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.told(), [Told::Left(window)]);
    p.drags((420, 420), MENU);
    p.drags((420, 420), 0);
    assert_eq!(p.told(), moved);

    p.over(AT, 0);
    p.press();
    p.drag(FIXED, BOX, PARENT);
    p.told();
    for buttons in [SELECT | MENU, SELECT] {
        p.drags(AT, buttons);
        assert_eq!(p.told(), [], "Menu pressed in it is no click");
    }
    p.drags(AT, 0);
    assert_eq!(p.told(), [Told::Dragged(BOX), Told::Came(window)]);
}

/// A button let go and pressed again before the task polls ends the drag, its
/// task given its box before the press is made anything of.
#[test]
fn a_press_that_follows_a_drag_s_end_is_a_click_of_its_own() {
    let mut p = Probe::of(WINDOW, TITLED, 6);
    let window = p.window;
    p.press();
    p.drag(FIXED, BOX, PARENT);
    assert_eq!(p.told(), [Told::Left(window)]);
    p.drags(AT, 0);
    p.over(AT, SELECT);
    assert_eq!(
        p.told(),
        [
            Told::Dragged(BOX),
            Told::Came(window),
            Told::Click(AT, SELECT)
        ]
    );
    p.over((420, 420), SELECT);
    p.over((440, 440), SELECT);
    assert_eq!(p.told(), [Told::Click(AT, SELECT * DRAG)]);
}

#[test]
fn keys_go_on_being_typed_in_a_drag() {
    let mut p = Probe::new();
    let window = p.window;
    let minus = u32::MAX;
    let (x, y) = (100, (-100i32).cast_unsigned());
    swi(
        &mut p.s,
        wimp::SET_CARET_POSITION,
        &[window, minus, x, y, 40, minus],
    )
    .expect("the caret");
    p.press();
    p.drag(FIXED, BOX, PARENT);
    p.told();
    input(&mut p.s, InputEvent::Typed { code: 96 });
    assert_eq!(p.told(), [Told::Key(96)]);
    p.drags(AT, 0);
    assert_eq!(p.told(), [Told::Dragged(BOX), Told::Came(window)]);
}

/// The pointer's whereabouts past the window it was pressed in: another
/// window of the session's, an icon on the bar, or nothing of its.
#[test]
fn a_drag_is_let_go_over_whatever_of_the_session_s_the_pointer_is_over() {
    const WIDE: [i32; 4] = [0, 0, 1280, 960];
    let mut p = Probe::new();
    let first = p.window;
    let second = window(&mut p.s, [850, 200, 1100, 700], TITLED, CLICK);
    let icon = bar_icon(&mut p.s, BAR_RIGHT, 0x3002, [0; 3], (68, 68));
    p.told();
    for (over, at, place, came) in [
        (
            Under::Window(second),
            (900, 400),
            (second, NONE),
            Some(second),
        ),
        (Under::BarIcon(icon), (700, 100), (BAR_LEFT, icon), None),
        (Under::Nothing, (400, 800), (NONE, NONE), None),
    ] {
        let what = format!("{over:?}");
        p.press();
        p.drag(FIXED, BOX, WIDE);
        assert_eq!(p.told(), [Told::Left(first)], "{what}");
        p.drags_over(at, over, SELECT);
        assert_eq!(p.told(), [], "{what}: no window is told of it");
        let (window, icon) = place;
        assert_eq!(p.info(), (at, SELECT, window, icon), "{what}");
        p.drags_over(at, over, 0);
        let (dx, dy) = (at.0 - AT.0, at.1 - AT.1);
        let let_go = [BOX[0] + dx, BOX[1] + dy, BOX[2] + dx, BOX[3] + dy];
        let mut expected = vec![Told::Dragged(let_go)];
        expected.extend(came.map(Told::Came));
        assert_eq!(p.told(), expected, "{what}");
        assert_eq!(p.info(), (at, 0, window, icon), "{what}: as it was let go");
        // Back where the next begins.
        p.over(AT, 0);
        let mut back: Vec<Told> = came.map(Told::Left).into_iter().collect();
        back.push(Told::Came(first));
        assert_eq!(p.told(), back, "{what}");
    }
}

/// Every type RISC OS names no window drag or drawn box by moves a box; type
/// nought moves nothing; and a box may name any window, or none.
#[test]
fn a_type_risc_os_does_not_name_moves_a_box() {
    for kind in [5, 14, 15, 16, 100, 256, 0x7FFF_FFFF, u32::MAX, 0x8000_0005] {
        let mut p = Probe::new();
        let window = p.window;
        p.press();
        p.asks(&block(12345, kind, BOX, PARENT), None)
            .expect("begun");
        assert_eq!(p.told(), [Told::Left(window)], "type {kind:#X}");
        p.drags((420, 420), SELECT);
        p.drags((420, 420), 0);
        assert_eq!(
            p.told(),
            [Told::Dragged([400, 410, 500, 470]), Told::Came(window)],
            "type {kind:#X}"
        );
    }
    let mut p = Probe::new();
    p.press();
    p.drag(0, BOX, PARENT);
    assert_eq!((p.shown(), p.told()), (None, vec![]));
}

#[test]
fn a_drag_of_a_window_there_is_not_is_refused() {
    for kind in [MOVE, SIZE, ACROSS, DOWN, SCROLL] {
        let mut p = Probe::new();
        p.press();
        p.drag(FIXED, BOX, PARENT);
        let refused = p.asks(&block(12345, kind, BOX, PARENT), None);
        assert_eq!(refused, Err(0x288), "type {kind}");
        assert_eq!(
            p.shown().expect("told").bounds,
            Some(HELD),
            "the one before it goes on"
        );
    }
}

/// With R2 "TASK", R3's first bit keeps the corner a box is pulled out from
/// to its window's work area, as that scrolls or its window moves.
#[test]
fn a_box_pulled_out_keeps_to_the_work_area_where_it_is_asked_to() {
    const HALVES: [i32; 4] = [400, 400, 480, 450];
    const VISIBLE: [i32; 4] = [300, 300, 700, 600];
    type Change = fn(&mut [i32; 6]);
    let scrolled = |placed: &mut [i32; 6]| (placed[4], placed[5]) = (40, -60);
    let moved = |placed: &mut [i32; 6]| {
        for (edge, by) in placed.iter_mut().zip([100, 50, 100, 50, 0, 0]) {
            *edge += by;
        }
    };
    let changes: [Change; 2] = [scrolled, moved];
    for (kind, flags, change, let_go) in [
        (FIXED, 1, 0, [420, 420, 500, 470]),
        (PULLED, 0, 0, [400, 420, 500, 450]),
        (PULLED, 1, 0, [360, 420, 500, 510]),
        (PULLED, 2, 0, [400, 420, 500, 450]),
        (PULLED, 3, 0, [360, 420, 500, 510]),
        (POINT, 1, 0, [420, 420, 420, 420]),
        (FIXED, 1, 1, [420, 420, 500, 470]),
        (PULLED, 1, 1, [500, 420, 500, 500]),
    ] {
        let mut p = Probe::of(VISIBLE, TITLED, CLICK);
        p.press();
        let words = block(p.window, kind, HALVES, VISIBLE);
        p.asks(&words, Some(flags)).expect("begun");
        p.told();
        p.reopened(changes[change]);
        p.told();
        p.drags((420, 420), SELECT);
        p.drags((420, 420), 0);
        assert_eq!(
            p.told().first(),
            Some(&Told::Dragged(let_go)),
            "type {kind}, flags {flags}, change {change}"
        );
    }
}

#[test]
fn a_box_shown_within_a_window_is_told_what_shows_of_it() {
    let mut p = Probe::new();
    let second = window(&mut p.s, [750, 300, 1100, 600], TITLED, CLICK);
    p.told();
    p.press();
    for (named, within) in [(p.window, WINDOW), (second, [750, 300, 1100, 600])] {
        for (flags, look) in [(1, Look::Band), (2, Look::BandWithin(within))] {
            p.asks(&block(named, FIXED, BOX, PARENT), Some(flags))
                .expect("begun");
            assert_eq!(p.shown().expect("told").look, look, "flags {flags}");
        }
    }
    // One that shows nothing has it told as far off as the desktop goes.
    let empty = window(&mut p.s, [900, 600, 900, 600], NEW_FORMAT, CLICK);
    for named in [empty, 12345] {
        p.asks(&block(named, FIXED, BOX, PARENT), Some(2))
            .expect("begun");
        let Look::BandWithin([x0, y0, x1, y1]) = p.shown().expect("told").look else {
            panic!("within {named}");
        };
        assert!(
            x0 > 100_000 && x1 > x0 && y0 < -100_000 && y1 > y0,
            "{named}"
        );
    }
}

/// Windows dragged by their tasks are asked to open as they go, and their
/// tasks are told of no box: scrolled as far as their sliders are dragged.
#[test]
fn a_drag_of_a_window_asks_it_to_open_as_genuine_risc_os_asks() {
    const VISIBLE: [i32; 4] = [300, 300, 700, 600];
    let went = |visible| Told::Open(visible, (0, 0));
    let scrolled = |x, y| Told::Open(VISIBLE, (x, y));
    let to = [(420, 380), (500, 460), (-1500, -1540), (1500, 1460)];
    for (kind, asked) in [
        (
            MOVE,
            [
                went([320, 280, 720, 580]),
                went([400, 360, 800, 660]),
                went([-100, -100, 300, 200]),
                went([1178, 858, 1578, 1158]),
            ],
        ),
        (
            ACROSS,
            [
                scrolled(63, 0),
                scrolled(313, 0),
                scrolled(0, 0),
                scrolled(600, 0),
            ],
        ),
        (
            DOWN,
            [
                scrolled(0, -91),
                scrolled(0, 0),
                scrolled(0, -700),
                scrolled(0, 0),
            ],
        ),
        (
            SCROLL,
            [
                scrolled(63, -91),
                scrolled(313, 0),
                scrolled(0, -700),
                scrolled(600, 0),
            ],
        ),
    ] {
        let mut p = Probe::of(VISIBLE, 0xFF00_0002, CLICK);
        let window = p.window;
        p.press();
        p.drag(kind, [1, 2, 3, 4], [5, 6, 7, 8]);
        assert_eq!(p.told(), [], "type {kind}: nothing is told of the pointer");
        for (at, asked) in to.into_iter().zip(asked) {
            p.drags_over(at, Under::Window(window), SELECT);
            assert_eq!(p.told(), [asked], "type {kind} at {at:?}");
        }
        p.drags_over(to[3], Under::Window(window), 0);
        assert_eq!(
            p.told(),
            [Told::Left(window), Told::Came(window)],
            "type {kind}: once it is over"
        );
    }
}

#[test]
fn a_window_s_size_is_dragged_from_its_bottom_right() {
    let mut p = Probe::of([300, 300, 700, 600], 0xFF00_0002, CLICK);
    let window = p.window;
    p.press();
    p.drag(SIZE, [0; 4], [0; 4]);
    assert_eq!(
        p.shown().expect("told").bounds,
        Some([164, -180, 1001, 583]),
        "from its least to its work area across, and down to the screen"
    );
    for (at, visible) in [
        ((420, 380), [300, 280, 720, 600]),
        ((500, 460), [300, 360, 800, 600]),
    ] {
        p.drags(at, SELECT);
        assert_eq!(p.told(), [Told::Open(visible, (0, 0))], "{at:?}");
    }
    let least = p.shown().expect("told").bounds.expect("bounds");
    p.drags_over((0, 959), Under::Window(window), SELECT);
    let [Told::Open([300, y0, x1, 600], (0, 0))] = p.told()[..] else {
        panic!("asked to open as small as it may be");
    };
    assert_eq!((x1 - 700, y0 - 300), (least[0] - AT.0, least[3] - 1 - AT.1));
    let mut titled = Probe::new();
    titled.press();
    titled.drag(SIZE, [0; 4], [0; 4]);
    assert_eq!(
        titled.shown().expect("told").bounds,
        Some([-112, -18, 801, 897]),
        "one with a title bar alone"
    );
}

/// A window closed in its own drag has none; one of a box goes on past its
/// window's closing, to be let go.
#[test]
fn a_window_that_closes_takes_its_own_drag_and_no_other() {
    let close = |p: &mut Probe, number: u32| {
        let window = p.window;
        p.s.kernel.os().write_word(BLOCK, window).expect("it");
        swi(&mut p.s, number, &[0, BLOCK]).expect("gone");
    };
    for number in [wimp::CLOSE_WINDOW, wimp::DELETE_WINDOW] {
        let mut p = Probe::new();
        p.press();
        p.drag(MOVE, BOX, PARENT);
        assert_eq!(p.told(), []);
        close(&mut p, number);
        assert_eq!((p.shown(), p.told()), (None, vec![]), "its own");
        // The press it held goes with it, so nothing would end this one.
        let mut p = Probe::new();
        p.press();
        p.drag(FIXED, BOX, PARENT);
        assert_eq!(p.told(), [Told::Left(p.window)]);
        close(&mut p, number);
        assert_eq!(p.told(), [Told::Dragged(BOX)], "a box's");
        assert_eq!(p.shown(), None);
    }
}

#[test]
fn a_task_that_closes_down_takes_its_drag_with_it() {
    let mut p = Probe::new();
    p.press();
    p.drag(FIXED, BOX, PARENT);
    p.told();
    let task = swi(&mut p.s, wimp::READ_SYS_INFO, &[5]).expect("it").r[0];
    swi(&mut p.s, wimp::CLOSE_DOWN, &[task, TASK]).expect("closed");
    assert_eq!(p.shown(), None);
    initialise(&mut p.s, "Next", Some(&[]));
    let mut told = p.told();
    told.retain(|told| !matches!(told, Told::Message(_)));
    assert_eq!(told, [], "nothing of it left to give");
}

/// Where a writable icon's text lies.
const WRITTEN: u32 = 0xB000;

/// `p`'s window given a writable icon holding "abcdefgh", the caret in it.
fn written(p: &mut Probe) {
    let window = p.window;
    let mut os = p.s.kernel.os();
    os.write_terminated(WRITTEN, b"abcdefgh", 13, 20)
        .expect("its text");
    let edges = [100, -320, 400, -280].map(i32::cast_unsigned);
    let mut icon = vec![window];
    icon.extend(edges);
    icon.extend([0x0700_F13D, WRITTEN, u32::MAX, 20]);
    os.write_words(BLOCK, &icon).expect("the block");
    let icon = swi(&mut p.s, wimp::CREATE_ICON, &[0, BLOCK])
        .expect("made")
        .r[0];
    let minus = u32::MAX;
    swi(
        &mut p.s,
        wimp::SET_CARET_POSITION,
        &[window, icon, 0, 0, minus, 0],
    )
    .expect("the caret");
    p.told();
}

/// Its text once `code` is typed.
fn typed(p: &mut Probe, code: u8) -> Vec<u8> {
    input(&mut p.s, InputEvent::Typed { code: code.into() });
    p.told();
    let mut os = p.s.kernel.os();
    let (text, _) = os.read_until(WRITTEN, 20, |b| b == 13).expect("its text");
    text
}

/// Type 13 has the press in progress select text where the caret is, as one
/// that went down there does.
#[test]
fn a_drag_of_text_selects_in_the_caret_s_icon() {
    let mut p = Probe::new();
    p.press();
    p.drag(TEXT, BOX, PARENT);
    assert_eq!(
        (p.shown(), p.told()),
        (None, vec![]),
        "with no caret, nothing"
    );
    p.drags(AT, 0);
    p.told();
    written(&mut p);
    p.press();
    p.drag(TEXT, BOX, PARENT);
    assert_eq!((p.shown(), p.told()), (None, vec![]), "no box of its own");
    p.over((480, 400), SELECT);
    p.over((480, 400), 0);
    p.told();
    let text = typed(&mut p, b'X');
    assert!(
        text.len() < 8 && text.contains(&b'X'),
        "what was dragged over is typed over: {:?}",
        String::from_utf8_lossy(&text)
    );
}

/// A press let go past every window of the session's is over: no drag of text
/// takes it up.
#[test]
fn a_press_let_go_over_nothing_is_no_press_to_select_by() {
    let mut p = Probe::new();
    written(&mut p);
    p.press();
    p.drag(FIXED, BOX, [0, 0, 1280, 960]);
    p.told();
    p.drags_over((400, 800), Under::Nothing, 0);
    p.told();
    p.drag(TEXT, BOX, PARENT);
    p.over((480, 400), 0);
    p.told();
    let text = typed(&mut p, b'X');
    assert_eq!(text.len(), 9, "{:?}", String::from_utf8_lossy(&text));
}

/// A [`Probe`] with a [`logger`] of three routines, and their addresses, the
/// logger's own first.
fn logging() -> (Probe, [u32; 4]) {
    let mut p = Probe::new();
    let program = format!(
        "{}!&{NOTED:X}=C%:!&{:X}=f1:!&{:X}=f2:!&{:X}=f3:END",
        logger(3),
        NOTED + 4,
        NOTED + 8,
        NOTED + 12
    );
    let outcome = basic(&mut p.s, &program, 1 << 22);
    assert!(
        matches!(outcome, Outcome::Ended(Ended::Exit { .. })),
        "{outcome:?}"
    );
    let mut noted = [0; 4];
    let mut os = p.s.kernel.os();
    os.read_words(NOTED, &mut noted).expect("noted");
    (p, noted)
}

/// A drawn box's block: its routines draw it, remove it and, where `moves`
/// names one, move it.
fn drawn_by(p: &Probe, kind: u32, routines: [u32; 4], moves: u32) -> Vec<u32> {
    let mut words = block(p.window, kind, BOX, PARENT);
    words.extend([routines[0], routines[1], routines[2], moves]);
    words
}

/// Each routine called since this was last asked: which of the logger's, the
/// box now and what it was.
fn called(p: &mut Probe, at: u32) -> Vec<(u32, [i32; 4], [i32; 4])> {
    let calls = logged(&mut p.s, at);
    p.s.kernel.os().write_word(at, 0).expect("cleared");
    let boxed = |words: &[u32]| core::array::from_fn(|n| words[n].cast_signed());
    calls
        .iter()
        .map(|call| (call[0], boxed(&call[1..5]), boxed(&call[5..9])))
        .collect()
}

const DRAW: u32 = 1;
const REMOVE: u32 = 2;
const MOVED: u32 = 3;
const SHIFTED: [i32; 4] = [400, 410, 500, 470];

#[test]
fn a_box_s_routines_draw_move_and_remove_it_as_genuine_risc_os_calls_them() {
    for (kind, moves, shifted) in [
        (DRAWN, true, SHIFTED),
        (DRAWN, false, SHIFTED),
        (DRAWN_PULLED, true, [380, 410, 500, 450]),
        (DRAWN_PULLED, false, [380, 410, 500, 450]),
    ] {
        let (mut p, routines) = logging();
        let at = routines[0];
        let named = if moves { routines[3] } else { 0 };
        let what = format!("type {kind}, moves {moves}");
        p.press();
        let words = drawn_by(&p, kind, routines, named);
        p.asks(&words, None).expect("begun");
        assert_eq!(called(&mut p, at), [(DRAW, BOX, BOX)], "{what}: at once");
        assert_eq!(p.told(), [Told::Left(p.window)], "{what}");
        assert_eq!(called(&mut p, at), [], "{what}: nothing is due yet");
        p.s.pass_time(2);
        p.told();
        let still = |rect| {
            if moves {
                vec![(MOVED, rect, rect)]
            } else {
                vec![]
            }
        };
        assert_eq!(called(&mut p, at), still(BOX), "{what}: its dashes march");
        p.drags((420, 420), SELECT);
        p.told();
        let there = if moves {
            vec![(MOVED, shifted, BOX)]
        } else {
            vec![(REMOVE, BOX, BOX), (DRAW, shifted, BOX)]
        };
        assert_eq!(called(&mut p, at), there, "{what}: moved");
        p.s.pass_time(2);
        p.told();
        assert_eq!(called(&mut p, at), still(shifted), "{what}: still again");
        assert_eq!(p.shown().expect("told").look, Look::Unseen);
        p.drags((420, 420), 0);
        let over = [Told::Dragged(shifted), Told::Came(p.window)];
        assert_eq!(p.told(), over, "{what}");
        assert_eq!(called(&mut p, at), [(REMOVE, shifted, shifted)], "{what}");
    }
}

/// Types 10 and 11 last until they are cancelled, the pointer telling
/// windows of itself and its clicks as ever.
#[test]
fn a_box_that_outlives_its_buttons_follows_the_pointer_until_cancelled() {
    for (kind, moves) in [(DRAWN_ON, true), (DRAWN_PULLED_ON, false)] {
        let (mut p, routines) = logging();
        let at = routines[0];
        let named = if moves { routines[3] } else { 0 };
        p.press();
        let words = drawn_by(&p, kind, routines, named);
        p.asks(&words, None).expect("begun");
        assert_eq!(p.told(), [], "type {kind}: no window is left");
        called(&mut p, at);
        p.over((420, 420), 0);
        assert_eq!(p.told(), [], "type {kind}: let go, it goes on");
        let first = if kind == DRAWN_ON {
            SHIFTED
        } else {
            [380, 410, 500, 450]
        };
        let last = called(&mut p, at);
        assert_eq!(last.last().map(|call| call.1), Some(first), "type {kind}");
        p.over((440, 400), 0);
        p.over((440, 400), SELECT);
        assert_eq!(p.told(), [Told::Click((440, 400), SELECT)], "type {kind}");
        let second = if kind == DRAWN_ON {
            [420, 390, 520, 450]
        } else {
            [380, 390, 520, 450]
        };
        let last = called(&mut p, at);
        assert_eq!(last.last().map(|call| call.1), Some(second), "type {kind}");
        p.cancel();
        assert_eq!(called(&mut p, at), [(REMOVE, second, second)]);
        p.over((440, 400), 0);
        assert_eq!(p.told(), [], "type {kind}: with no box to give");
    }
}

#[test]
fn a_drawn_box_is_removed_as_it_is_cancelled_or_another_begins() {
    let (mut p, routines) = logging();
    let at = routines[0];
    p.press();
    let words = drawn_by(&p, DRAWN, routines, routines[3]);
    p.asks(&words, None).expect("begun");
    p.told();
    called(&mut p, at);
    let mut other = words.clone();
    other[2..4].fill(300);
    p.asks(&other, None).expect("another");
    let rect = [300, 300, 480, 450];
    assert_eq!(
        called(&mut p, at),
        [(REMOVE, BOX, BOX), (DRAW, rect, rect)],
        "in one call"
    );
    p.cancel();
    assert_eq!(called(&mut p, at), [(REMOVE, rect, rect)]);
}

/// Routines that draw a dotted line across the top of a box, exclusive or as
/// the Wimp leaves them to: one where it is now, and one that draws it where
/// it was too, where it has moved. Their addresses are left at [`NOTED`].
const LINER: &str = "\
SYS\"OS_Module\",6,,,256 TO ,,C%
FOR pass%=0 TO 2 STEP 2:P%=C%:[OPT pass%
.line STMFD R13!,{R0-R4,R14}:MOV R4,R2:MOV R2,R3:MOV R1,R0:MOV R0,#4:SWI \"XOS_Plot\"
MOV R1,R4:LDR R2,[R13,#12]:MOV R0,#21:SWI \"XOS_Plot\"
LDMFD R13!,{R0-R4,PC}
.shift STMFD R13!,{R0-R4,R14}:BL line:TEQ R0,R4:TEQEQ R3,R7:LDMEQFD R13!,{R0-R4,PC}
MOV R0,R4:MOV R1,R5:MOV R2,R6:MOV R3,R7:BL line:LDMFD R13!,{R0-R4,PC}
]:NEXT
!&9F00=line:!&9F04=shift:END
";
/// A drawn box's words after its parent for [`LINER`]'s routines, assembled.
fn liner(p: &mut Probe) -> [u32; 4] {
    let outcome = basic(&mut p.s, LINER, 1 << 22);
    assert!(
        matches!(outcome, Outcome::Ended(Ended::Exit { .. })),
        "{outcome:?}"
    );
    let mut noted = [0; 2];
    let mut os = p.s.kernel.os();
    os.read_words(NOTED, &mut noted).expect("noted");
    let [line, shift] = noted;
    [0, line, line, shift]
}

/// The dots of the line a box's routine drew, as the desktop shows the
/// window: `#` for one drawn, from `x` for 32 pixels at `y` on the screen.
fn dots(p: &mut Probe, (x, y): Spot) -> String {
    let [x0, _, _, y1] = p.visible(p.window);
    let (column, row) = pixel((x, y), (x0, y1));
    let mut os = p.s.kernel.os();
    let desktop = os.wimp_desktop().expect("the Wimp's");
    (desktop.damage)(&mut os, &mut |_, _, _| {});
    let mut line = Vec::new();
    (desktop.line)(&mut os, p.window, row.cast_unsigned(), &mut line).expect("the row");
    let from = usize::try_from(column).expect("in it");
    line[from..from + 32]
        .iter()
        .map(|&pixel| if pixel == 0x00FF_FFFF { '.' } else { '#' })
        .collect()
}

/// The dashes a box is drawn with march as it stands still, each move drawing
/// what takes the old to the new, and go when it does; those of the next go
/// on from them.
#[test]
fn a_drawn_box_s_dashes_march_in_its_window_and_leave_nothing_behind() {
    const LINE: [i32; 4] = [400, 400, 480, 500];
    let mut p = Probe::new();
    let routines = liner(&mut p);
    let blank = ".".repeat(32);
    let mut marched = 0;
    for _ in 0..2 {
        p.press();
        let mut words = block(p.window, DRAWN, LINE, WINDOW);
        words.extend(routines);
        assert_eq!(dots(&mut p, (400, 500)), blank);
        p.asks(&words, None).expect("begun");
        for _ in 0..3 {
            let dashes: String = (0..32)
                .map(|n| if (n + 8 - marched) % 8 < 6 { '#' } else { '.' })
                .collect();
            assert_eq!(dots(&mut p, (400, 500)), dashes, "marched {marched}");
            p.told();
            p.s.pass_time(2);
            p.told();
            marched = (marched + 1) % 8;
        }
        p.drags((420, 420), SELECT);
        p.told();
        assert_eq!(
            dots(&mut p, (400, 500))[..10],
            blank[..10],
            "gone from there"
        );
        assert_ne!(dots(&mut p, (420, 520)), blank, "to here");
        p.drags((420, 420), 0);
        p.told();
        for at in [(400, 500), (420, 520)] {
            assert_eq!(dots(&mut p, at), blank, "nothing left behind");
        }
        p.over(AT, 0);
        p.told();
    }
}

/// Flag bit 1 has a box drawn no further than what shows of its window.
#[test]
fn a_drawn_box_shown_within_a_window_is_drawn_no_further() {
    let mut p = Probe::new();
    let routines = liner(&mut p);
    let second = window(&mut p.s, [440, 300, 700, 650], TITLED, CLICK);
    p.told();
    p.over(AT, SELECT);
    p.told();
    let shown_in = |p: &mut Probe, named: u32, flags: u32| {
        let mut words = block(named, DRAWN, [400, 400, 480, 500], WINDOW);
        words.extend(routines);
        p.asks(&words, Some(flags)).expect("begun");
        let shown = dots(p, (400, 500));
        p.cancel();
        shown.contains('#')
    };
    let first = p.window;
    assert!(shown_in(&mut p, first, 0));
    assert!(shown_in(&mut p, first, 2), "in the window it is over");
    assert!(
        !shown_in(&mut p, second, 2),
        "not where another alone shows"
    );
}
