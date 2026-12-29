use super::*;
use crate::driver::display::DisplayFormat;
use crate::input::PointerButtonCode;
use crate::window_ipc::WindowRequest;

const AREA: DragArea = DragArea {
    left: -40,
    top: 0,
    right: 600,
    bottom: 400,
};
const EVERY_LOOK: [HostedDragLook; 4] = [
    HostedDragLook::Unseen,
    HostedDragLook::Band { within: None },
    HostedDragLook::Band { within: Some(AREA) },
    HostedDragLook::Picture(picture(3, 2)),
];

const fn picture(width_px: u32, height_px: u32) -> HostedPicture {
    HostedPicture {
        shm_handle: 7,
        width_px,
        height_px,
        stride_bytes: width_px * 4,
        format: DisplayFormat::Bgra8888,
    }
}

const fn at(x: i32, y: i32) -> DragSpot {
    DragSpot { x, y }
}

const fn drag(look: HostedDragLook, follow: DragFollow) -> HostedDrag {
    HostedDrag {
        window_id: 0x0003_0000_0001,
        from: at(100, 50),
        corners: [at(80, 40), at(120, 90)],
        follow,
        bounds: AREA,
        look,
    }
}

/// `drag`'s request as a caller sends it, `change` made to its bytes, read
/// back.
fn read_back(drag: HostedDrag, change: impl FnOnce(&mut [u8])) -> Result<WindowRequest, Errno> {
    let mut bytes = [0; WindowRequest::MAX_WIRE_LEN];
    let request = WindowRequest::CarryHostedDrag(drag);
    let len = request.encode(&mut bytes).expect("encodable");
    assert_eq!(len, request.wire_len());
    change(&mut bytes[..len]);
    WindowRequest::from_bytes(&bytes[..len])
}

#[test]
fn a_carried_drag_and_its_dropping_round_trip() {
    let most = HOSTED_DRAG_PICTURE_MAX_SIDE;
    let looks = EVERY_LOOK
        .into_iter()
        .chain([HostedDragLook::Picture(picture(most, most))]);
    for look in looks {
        for follow in [DragFollow::Both, DragFollow::Second] {
            let drag = drag(look, follow);
            let sent = read_back(drag, |_| {});
            assert_eq!(sent, Ok(WindowRequest::CarryHostedDrag(drag)));
        }
    }
    let request = WindowRequest::DropHostedDrag { window_id: 9 };
    let mut bytes = [0; WindowRequest::MAX_WIRE_LEN];
    let len = request.encode(&mut bytes).expect("encodable");
    assert_eq!(WindowRequest::from_bytes(&bytes[..len]), Ok(request));
}

#[test]
fn a_drag_of_no_window_or_too_large_a_picture_or_an_area_turned_about_is_refused() {
    let most = HOSTED_DRAG_PICTURE_MAX_SIDE;
    for (width, height) in [(most + 1, 1), (1, most + 1)] {
        let look = HostedDragLook::Picture(picture(width, height));
        let sent = read_back(drag(look, DragFollow::Both), |_| {});
        assert_eq!(sent, Err(Errno::LengthOutOfRange), "{width} by {height}");
    }
    let mut nowhere = drag(HostedDragLook::Unseen, DragFollow::Both);
    nowhere.window_id = 0;
    assert!(read_back(nowhere, |_| {}).is_err());

    let sideways = DragArea {
        left: 1,
        right: 0,
        ..AREA
    };
    let upside_down = DragArea {
        top: 1,
        bottom: 0,
        ..AREA
    };
    for area in [sideways, upside_down] {
        let mut kept = drag(HostedDragLook::Unseen, DragFollow::Both);
        kept.bounds = area;
        assert_eq!(read_back(kept, |_| {}), Err(Errno::OutOfRange));
        let band = HostedDragLook::Band { within: Some(area) };
        let clipped = drag(band, DragFollow::Both);
        assert_eq!(read_back(clipped, |_| {}), Err(Errno::OutOfRange));
    }
}

/// Each drag has one encoding: what its look does not use is nought.
#[test]
fn what_a_look_does_not_use_is_refused_unless_nought() {
    let unseen = drag(HostedDragLook::Unseen, DragFollow::Both);
    for stray in [
        REQUEST_HEADER_LEN,
        ROUTE_OFFSET,
        SURFACE_ID_OFFSET - 1,
        WITHIN_OFFSET,
    ] {
        let sent = read_back(unseen, |bytes| bytes[stray] = 1);
        assert_eq!(sent, Err(Errno::BadMagic), "byte {stray}");
    }
    for (code, past) in [
        (FOLLOW_OFFSET, FOLLOW_SECOND + 1),
        (LOOK_OFFSET, LOOK_PICTURE + 1),
    ] {
        let sent = read_back(unseen, |bytes| bytes[code] = past);
        assert_eq!(sent, Err(Errno::OutOfRange), "byte {code}");
    }
    let band = drag(EVERY_LOOK[1], DragFollow::Both);
    let sent = read_back(band, |bytes| bytes[WITHIN_OFFSET] = 1);
    assert_eq!(sent, Err(Errno::BadMagic), "a band kept within nothing");
    let pictured = drag(EVERY_LOOK[3], DragFollow::Both);
    let sent = read_back(pictured, |bytes| bytes[ROUTE_OFFSET] = 1);
    assert_eq!(
        sent,
        Err(Errno::BadMagic),
        "a picture's events go nowhere else"
    );
}

#[test]
fn the_box_follows_the_pointer_while_that_stays_within_its_bounds() {
    let moved = drag(HostedDragLook::Unseen, DragFollow::Both);
    assert_eq!(
        moved.corners_at(moved.from),
        moved.corners,
        "where it began"
    );
    assert_eq!(moved.corners_at(at(110, 45)), [at(90, 35), at(130, 85)]);
    assert_eq!(
        moved.corners_at(at(-900, 900)),
        [at(-60, 390), at(-20, 440)],
        "the pointer taken to stop at its bounds"
    );
    let pulled = drag(HostedDragLook::Unseen, DragFollow::Second);
    assert_eq!(pulled.corners_at(at(60, 20)), [at(80, 40), at(80, 60)]);

    let mut far = moved;
    far.bounds = DragArea::EVERYWHERE;
    far.from = at(i32::MIN, i32::MIN);
    assert_eq!(
        far.corners_at(at(i32::MAX, i32::MAX)),
        [at(i32::MAX, i32::MAX); 2],
        "held where the numbers end"
    );
}

#[test]
fn a_drag_s_pointer_round_trips_past_its_window_and_over_each_thing() {
    let button = PointerButtonCode::Secondary;
    for action in [
        PointerAction::Moved,
        PointerAction::Pressed(button),
        PointerAction::Released(button),
    ] {
        for over in [
            HostedDragOver::Elsewhere,
            HostedDragOver::Window(4),
            HostedDragOver::Slot(5),
        ] {
            let event = WindowEvent::HostedDrag {
                window_id: 9,
                at: at(-3, 4000),
                over,
                action,
                modifiers: Modifiers::default(),
            };
            assert_eq!(event.window_id(), Some(9));
            assert_eq!(event.pointer_action(), Some(action));
            assert_eq!(WindowEvent::from_bytes(&event.to_le_bytes()), Ok(event));
        }
    }
}

#[test]
fn a_drag_s_pointer_over_what_cannot_be_is_refused() {
    let event = WindowEvent::HostedDrag {
        window_id: 9,
        at: DragSpot::default(),
        over: HostedDragOver::Elsewhere,
        action: PointerAction::Moved,
        modifiers: Modifiers::default(),
    };
    let changed = |at: usize, byte: u8| {
        let mut bytes = event.to_le_bytes();
        bytes[at] = byte;
        WindowEvent::from_bytes(&bytes)
    };
    assert_eq!(changed(OVER_ID_OFFSET, 1), Err(Errno::BadMagic));
    for kind in [OVER_WINDOW, OVER_SLOT] {
        assert!(
            changed(OVER_OFFSET, kind.to_le_bytes()[0]).is_err(),
            "no number"
        );
    }
    let past = (OVER_SLOT + 1).to_le_bytes()[0];
    assert_eq!(changed(OVER_OFFSET, past), Err(Errno::OutOfRange));
    let cancelled = WindowEvent::HostedDrag {
        window_id: 9,
        at: DragSpot::default(),
        over: HostedDragOver::Elsewhere,
        action: PointerAction::Cancelled,
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        WindowEvent::from_bytes(&cancelled.to_le_bytes()),
        Err(Errno::OutOfRange),
        "a press taken away is told as any other"
    );
}
