//! Host tests for a guest application's drag as the desktop shows it.

use tairix_abi::driver::display::DisplayFormat;
use tairix_abi::window_ipc::{
    DragArea, DragFollow, DragSpot, HostedDrag, HostedDragLook, HostedPicture,
};
use tairix_abi::Errno;
use tairix_browse::marquee;
use tairix_geometry::{Point, Rect};
use tairix_wm::{Color, Compositor, Surface, WindowId};

use alloc::vec::Vec;

use super::Shown;
use crate::drag::tests::pressed;
use crate::shell::DesktopShell;
use crate::tests::{moved, PRIMARY_PRESS, PRIMARY_RELEASE, SECONDARY_PRESS, SECONDARY_RELEASE};

/// The window-channel id of the window [`pressed`] holds a press in.
const SOURCE: u64 = 7;
/// Where that window stands, and where in it the pointer is pressed.
const WINDOW: Point = Point::new(100, 100);
const PRESSED: DragSpot = DragSpot { x: 50, y: 40 };

const fn at(x: i32, y: i32) -> DragSpot {
    DragSpot { x, y }
}

/// A drag of a box 30 by 20 about the pointer, shown as `look`.
const fn boxed(look: HostedDragLook) -> HostedDrag {
    HostedDrag {
        window_id: SOURCE,
        from: PRESSED,
        corners: [at(40, 30), at(70, 50)],
        follow: DragFollow::Both,
        bounds: DragArea::EVERYWHERE,
        look,
    }
}

const BAND: HostedDragLook = HostedDragLook::Band { within: None };

/// A shell carrying `drag` from the press [`pressed`] holds.
fn carrying(drag: HostedDrag) -> (DesktopShell, Compositor, WindowId) {
    let (mut shell, mut comp, window) = pressed();
    shell
        .carry_guest_drag(&mut comp, window, drag, None)
        .expect("carried");
    (shell, comp, window)
}

/// The pointer moved to screen point (`x`, `y`) and the batch settled.
fn point(shell: &mut DesktopShell, comp: &mut Compositor, x: i32, y: i32) {
    let _ = shell.handle(moved(x, y), comp, 0);
    shell.settle(comp);
}

/// The windows showing the drag, the lowest first.
fn windows(shell: &DesktopShell) -> Vec<WindowId> {
    match shell.drag.guest.as_ref().map(|carried| &carried.shown) {
        None | Some(Shown::Nothing) => Vec::new(),
        Some(Shown::Picture(window)) => alloc::vec![*window],
        Some(Shown::Band(parts)) => parts.iter().flatten().copied().collect(),
    }
}

/// What the band shows: each part's place and colour, the lowest first.
fn shown(shell: &DesktopShell, comp: &Compositor) -> Vec<Rect> {
    windows(shell)
        .into_iter()
        .map(|window| comp.window(window).expect("on screen").bounds())
        .collect()
}

/// The parts of a band at `band`, less those with no extent.
fn parts(band: Rect, comp: &Compositor) -> Vec<Rect> {
    marquee::parts(band, comp.scale(), comp.theme())
        .into_iter()
        .map(|(part, _)| part)
        .filter(|part| !part.is_empty())
        .collect()
}

#[test]
fn a_box_is_marked_out_as_a_selection_is_and_goes_with_the_pointer() {
    let (mut shell, mut comp, _) = carrying(boxed(BAND));
    let began = Rect::new(140, 130, 30, 20);
    assert_eq!(shown(&shell, &comp), parts(began, &comp));
    let windows = windows(&shell);
    point(&mut shell, &mut comp, 900, 500);
    assert_eq!(
        shown(&shell, &comp),
        parts(Rect::new(890, 490, 30, 20), &comp),
        "past its window's edges"
    );
    assert_eq!(self::windows(&shell), windows, "moved, not made again");
    let stack: Vec<WindowId> = comp.stacking().map(|(window, _)| window).collect();
    assert!(stack.ends_with(&windows), "above every window: {stack:?}");
    assert_eq!(
        comp.window_at(Point::new(900, 500)),
        None,
        "under no pointer"
    );
}

/// The pointer is free, and what is carried stops where the drag's bounds
/// have it: they are measured from where its window stood, wherever that is
/// moved.
#[test]
fn a_box_stops_at_its_bounds_though_the_pointer_goes_on() {
    let mut drag = boxed(BAND);
    drag.bounds = DragArea {
        left: 20,
        top: 10,
        right: 100,
        bottom: 60,
    };
    let (mut shell, mut comp, window) = carrying(drag);
    comp.move_window(window, Point::new(400, 300));
    point(&mut shell, &mut comp, 1500, 900);
    assert_eq!(
        shown(&shell, &comp),
        parts(Rect::new(190, 150, 30, 20), &comp),
        "where the pointer at its right and bottom bounds takes it"
    );
    assert_eq!(
        shell.guest_drag_spot(window),
        Some(at(1400, 800)),
        "the pointer told where it is"
    );
}

/// A box pulled out from a corner grows and turns about it; one with nothing
/// in it yet shows nothing, and its outline lies over its tint once it does.
#[test]
fn a_box_is_pulled_out_from_its_first_corner() {
    let mut drag = boxed(BAND);
    drag.corners = [PRESSED; 2];
    drag.follow = DragFollow::Second;
    let (mut shell, mut comp, _) = carrying(drag);
    assert_eq!(shown(&shell, &comp), [], "nothing in it");
    point(&mut shell, &mut comp, 190, 200);
    assert_eq!(
        shown(&shell, &comp),
        parts(Rect::new(150, 140, 40, 60), &comp),
        "its tint lowest"
    );
    point(&mut shell, &mut comp, 120, 90);
    assert_eq!(
        shown(&shell, &comp),
        parts(Rect::new(120, 90, 30, 50), &comp),
        "up and to the left of the corner"
    );
}

#[test]
fn a_box_kept_to_an_area_shows_nowhere_else() {
    let within = Some(DragArea {
        left: 0,
        top: 0,
        right: 119,
        bottom: 79,
    });
    let (mut shell, mut comp, _) = carrying(boxed(HostedDragLook::Band { within }));
    let client = Rect::new(WINDOW.x, WINDOW.y, 120, 80);
    let clipped = |band: Rect, comp: &Compositor| -> Vec<Rect> {
        parts(band, comp)
            .into_iter()
            .map(|part| part.intersection(&client))
            .filter(|part| !part.is_empty())
            .collect()
    };
    point(&mut shell, &mut comp, 215, 140);
    let part_way = clipped(Rect::new(205, 130, 30, 20), &comp);
    assert_eq!(shown(&shell, &comp), part_way);
    assert_eq!(part_way.len(), 4, "its right side cut off");
    point(&mut shell, &mut comp, 600, 600);
    assert_eq!(shown(&shell, &comp), [], "wholly outside it");
    point(&mut shell, &mut comp, 150, 140);
    assert_eq!(
        shown(&shell, &comp),
        parts(Rect::new(140, 130, 30, 20), &comp)
    );
}

#[test]
fn a_picture_goes_with_its_box_s_top_left_whichever_corner_is_given_first() {
    let picture = HostedPicture {
        shm_handle: 1,
        width_px: 30,
        height_px: 20,
        stride_bytes: 120,
        format: DisplayFormat::Bgra8888,
    };
    let mut drag = boxed(HostedDragLook::Picture(picture));
    drag.corners = [at(70, 30), at(40, 50)];
    let (mut shell, mut comp, window) = pressed();
    let pixels = Surface::filled(30, 20, Color::rgb(9, 8, 7).premultiply()).expect("a picture");
    shell
        .carry_guest_drag(&mut comp, window, drag, Some(pixels))
        .expect("carried");
    assert_eq!(shown(&shell, &comp), [Rect::new(140, 130, 30, 20)]);
    point(&mut shell, &mut comp, 160, 145);
    assert_eq!(shown(&shell, &comp), [Rect::new(150, 135, 30, 20)]);
}

#[test]
fn a_drag_is_carried_only_from_a_press_held_in_its_window() {
    let (mut shell, mut comp, window) = pressed();
    let elsewhere = crate::tests::opaque_window(&mut comp, Point::new(400, 400), 50, 50);
    let refused = Err(Errno::PermissionDenied);
    let drag = boxed(BAND);
    assert_eq!(
        shell.carry_guest_drag(&mut comp, elsewhere, drag, None),
        refused
    );
    let _ = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert_eq!(
        shell.carry_guest_drag(&mut comp, window, drag, None),
        refused,
        "its press over"
    );
    assert!(shell.drag.guest.is_none());
}

/// What shows a drag goes as its last button is let go, and where that was is
/// still told by the drag's places, once.
#[test]
fn a_drag_ends_with_its_last_button_which_is_still_told_by_its_places() {
    let (mut shell, mut comp, window) = carrying(boxed(BAND));
    let below = comp.window_count() - windows(&shell).len();
    let _ = shell.handle(SECONDARY_PRESS, &mut comp, 0);
    let _ = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    shell.settle(&mut comp);
    shell.guest_drag_told(&mut comp, window);
    assert_eq!(windows(&shell).len(), marquee::PARTS, "a button still held");

    point(&mut shell, &mut comp, 700, 300);
    let _ = shell.handle(SECONDARY_RELEASE, &mut comp, 0);
    shell.settle(&mut comp);
    assert_eq!(comp.window_count(), below, "taken down at once");
    assert_eq!(shell.guest_drag_spot(window), Some(at(600, 200)));
    shell.guest_drag_told(&mut comp, window);
    assert_eq!(shell.guest_drag_spot(window), None);

    let _ = shell.handle(moved(150, 140), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(shell.guest_drag_spot(window), None, "the next press's own");
}

/// A drag ends with the desktop taking the pointer, with its window, at its
/// host's asking and as another is carried: nothing of it is left.
#[test]
fn nothing_of_a_drag_is_left_however_it_is_ended() {
    type End = fn(&mut DesktopShell, &mut Compositor, WindowId);
    let ends: [(&str, End); 4] = [
        ("the pointer taken", |shell, comp, _| {
            shell.yield_pointer(comp);
        }),
        ("its window gone", |shell, comp, _| {
            assert_eq!(shell.abort_drag_for(comp, SOURCE), None);
        }),
        ("dropped", |shell, comp, _| {
            assert!(!shell.drop_guest_drag_from(comp, SOURCE + 1), "another's");
            assert!(shell.drop_guest_drag_from(comp, SOURCE));
        }),
        ("another carried", |shell, comp, window| {
            let unseen = boxed(HostedDragLook::Unseen);
            shell
                .carry_guest_drag(comp, window, unseen, None)
                .expect("in its place");
        }),
    ];
    for (how, end) in ends {
        let (mut shell, mut comp, window) = carrying(boxed(BAND));
        let below = comp.window_count() - windows(&shell).len();
        end(&mut shell, &mut comp, window);
        assert_eq!(comp.window_count(), below, "{how}");
    }
}

#[test]
fn a_box_is_marked_out_afresh_in_a_theme_switched_under_it() {
    let (mut shell, mut comp, _) = carrying(boxed(BAND));
    let before = windows(&shell);
    let dark = shell.session().active_theme().name() == tairix_theme::Theme::dark().name();
    let next = if dark {
        tairix_theme::ThemeId::LIGHT
    } else {
        tairix_theme::ThemeId::DARK
    };
    shell
        .session_mut()
        .set_theme(next)
        .expect("a built-in theme");
    assert!(shell.sync_theme(&mut comp));
    assert_ne!(windows(&shell), before, "made again in its colours");
    assert!(before.iter().all(|window| comp.window(*window).is_none()));
    assert_eq!(
        shown(&shell, &comp),
        parts(Rect::new(140, 130, 30, 20), &comp)
    );
}
