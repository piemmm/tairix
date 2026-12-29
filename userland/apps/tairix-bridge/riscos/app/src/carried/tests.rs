use super::*;
use tairix_abi::driver::display::DisplayFormat;

const SESSION: SessionId = 3;
const VIEW: DragView<'static> = DragView {
    window: 0x1234,
    from: [100, 150],
    corners: [[90, 125], [140, 155]],
    pulled: false,
    bounds: [10, 0, 260, 245],
    look: DragLook::Band { within: None },
};

fn carried(view: &DragView<'static>) -> (Carried, HostedDrag, &'static [u8]) {
    Carried::of(view, 7).expect("carried")
}

#[test]
fn a_drag_is_carried_as_its_guest_began_it() {
    let (begun, drag, pixels) = carried(&VIEW);
    assert_eq!((begun.window(), pixels), (0x1234, &[][..]));
    assert_eq!(
        drag,
        HostedDrag {
            window_id: 7,
            from: DragSpot { x: 100, y: 150 },
            corners: [DragSpot { x: 90, y: 125 }, DragSpot { x: 140, y: 155 }],
            follow: DragFollow::Both,
            bounds: DragArea {
                left: 10,
                top: 0,
                right: 260,
                bottom: 245
            },
            look: HostedDragLook::Band { within: None },
        }
    );
    let within = [0, 1, 2, 3];
    let pulled = DragView {
        pulled: true,
        look: DragLook::Band {
            within: Some(within),
        },
        ..VIEW
    };
    let (_, drag, _) = carried(&pulled);
    assert_eq!(drag.follow, DragFollow::Second);
    assert_eq!(
        drag.look,
        HostedDragLook::Band {
            within: Some(area(within))
        }
    );
}

#[test]
fn a_picture_goes_with_its_pixels() {
    let pixels = &[1, 2, 3, 0xFF, 0, 0, 0, 0];
    let pictured = DragView {
        look: DragLook::Picture {
            size: [2, 1],
            pixels,
        },
        ..VIEW
    };
    let (_, drag, sent) = carried(&pictured);
    assert_eq!(sent, pixels);
    let HostedDragLook::Picture(picture) = drag.look else {
        panic!("a picture: {drag:?}");
    };
    assert_eq!(
        (
            picture.width_px,
            picture.height_px,
            picture.stride_bytes,
            picture.format
        ),
        (2, 1, 8, DisplayFormat::Bgra8888)
    );
    let unheld = DragView {
        look: DragLook::Picture {
            size: [u32::MAX, 1],
            pixels,
        },
        ..VIEW
    };
    assert_eq!(Carried::of(&unheld, 7), None);
}

#[test]
fn a_press_the_desktop_takes_lets_the_drag_go_over_nothing_where_it_last_was() {
    let (mut begun, ..) = carried(&VIEW);
    let let_go = |x, y| InputEvent::Dragged {
        x,
        y,
        over: Under::Nothing,
        buttons: 0,
    };
    assert_eq!(begun.taken(), let_go(100, 150));
    begun.moved(DragSpot { x: -20, y: 400 });
    assert_eq!(begun.taken(), let_go(-20, 400));
}

#[test]
fn what_the_pointer_is_over_is_named_as_its_guest_names_it() {
    let shown = |id| (id == 40).then_some(0x1234);
    let slot = |session, icon| HostedDragOver::Slot(guestbar::slot_of(session, icon));
    for (over, named) in [
        (HostedDragOver::Elsewhere, Under::Nothing),
        (HostedDragOver::Window(40), Under::Window(0x1234)),
        (HostedDragOver::Window(41), Under::Nothing),
        (slot(SESSION, 0), Under::BarIcon(0)),
        (slot(SESSION, 9), Under::BarIcon(9)),
        (slot(SESSION + 1, 9), Under::Nothing),
        (HostedDragOver::Slot(SESSION << 32), Under::Nothing),
    ] {
        assert_eq!(under(over, SESSION, shown), named, "{over:?}");
    }
}
