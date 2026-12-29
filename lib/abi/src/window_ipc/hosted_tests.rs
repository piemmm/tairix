use super::*;
use crate::window_ipc::WindowRequest;

/// A request as a caller sends it.
#[derive(Clone, Copy)]
struct Frame {
    bytes: [u8; WindowRequest::MAX_WIRE_LEN],
    len: usize,
}

impl core::ops::Deref for Frame {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl core::ops::DerefMut for Frame {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes[..self.len]
    }
}

impl Frame {
    fn pop(&mut self) {
        self.len -= 1;
    }
}

/// `request` encoded as a caller sends it.
fn encoded(request: &WindowRequest) -> Frame {
    let mut bytes = [0; WindowRequest::MAX_WIRE_LEN];
    let len = request.encode(&mut bytes).expect("encodable");
    Frame { bytes, len }
}

fn slot(width_px: u32, height_px: u32) -> HostedSlot {
    HostedSlot {
        slot_id: 0x0003_0000_0001,
        event_endpoint: 0x900d,
        label: WindowTitle::new("SciCalc").expect("a label"),
        picture: HostedPicture {
            shm_handle: 7,
            width_px,
            height_px,
            stride_bytes: width_px * 4,
            format: DisplayFormat::Bgra8888,
        },
        place: 2,
        revision: 9,
    }
}

#[test]
fn a_hosted_slot_and_its_window_and_removal_round_trip() {
    let most = HOSTED_SLOT_PICTURE_MAX_SIDE;
    let round_trips = |request: WindowRequest| {
        let bytes = encoded(&request);
        assert_eq!(bytes.len(), request.wire_len());
        assert_eq!(WindowRequest::from_bytes(&bytes), Ok(request));
    };
    round_trips(WindowRequest::SetHostedSlot(slot(1, 1)));
    round_trips(WindowRequest::SetHostedSlot(slot(most, most)));
    round_trips(WindowRequest::RemoveHostedSlot { slot_id: 5 });
    for slot_id in [5, 0] {
        round_trips(WindowRequest::SetWindowSlot {
            window_id: 4,
            slot_id,
        });
    }
}

#[test]
fn a_hosted_slot_past_its_bounds_or_of_several_frames_or_no_id_is_refused() {
    let most = HOSTED_SLOT_PICTURE_MAX_SIDE;
    for (width, height) in [(most + 1, 1), (1, most + 1)] {
        let bytes = encoded(&WindowRequest::SetHostedSlot(slot(width, height)));
        assert_eq!(
            WindowRequest::from_bytes(&bytes),
            Err(Errno::LengthOutOfRange),
            "{width} by {height}"
        );
    }
    let good = encoded(&WindowRequest::SetHostedSlot(slot(4, 4)));
    let frames = super::super::FRAME_LAYOUT_AT;
    let mut two = good;
    put_u32(&mut two, frames, 2);
    assert_eq!(
        WindowRequest::from_bytes(&two),
        Err(Errno::LengthOutOfRange)
    );
    let mut unnamed = good;
    put_u64(&mut unnamed, super::super::SURFACE_ID_OFFSET, 0);
    assert_eq!(WindowRequest::from_bytes(&unnamed), Err(Errno::OutOfRange));
    let mut reserved = good;
    put_u64(&mut reserved, 16, crate::sysinfo::SYSINFO_ENDPOINT);
    assert_eq!(WindowRequest::from_bytes(&reserved), Err(Errno::OutOfRange));
    let mut long_label = good;
    long_label[LABEL_LEN_OFFSET] = u8::try_from(WINDOW_TITLE_MAX + 1).expect("small");
    assert!(WindowRequest::from_bytes(&long_label).is_err());
    let mut short = good;
    short.pop();
    assert!(WindowRequest::from_bytes(&short).is_err());
}

#[test]
fn a_removal_and_a_window_s_slot_name_no_zero_ids() {
    let removal = encoded(&WindowRequest::RemoveHostedSlot { slot_id: 5 });
    let mut zero = removal;
    put_u64(&mut zero, 8, 0);
    assert_eq!(WindowRequest::from_bytes(&zero), Err(Errno::OutOfRange));
    let shown = encoded(&WindowRequest::SetWindowSlot {
        window_id: 4,
        slot_id: 5,
    });
    let mut no_window = shown;
    put_u64(&mut no_window, 8, 0);
    assert_eq!(
        WindowRequest::from_bytes(&no_window),
        Err(Errno::OutOfRange)
    );
}

#[test]
fn a_press_round_trips_and_one_of_no_button_or_spare_bytes_is_refused() {
    for press in [SlotPress::Primary, SlotPress::Secondary, SlotPress::Middle] {
        let event = WindowEvent::HostedSlotPressed {
            slot_id: 0x0003_0000_0001,
            press,
            revision: 9,
        };
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        assert_eq!(event.window_id(), None, "the application's, not a window's");
    }
    let good = WindowEvent::HostedSlotPressed {
        slot_id: 5,
        press: SlotPress::Middle,
        revision: 1,
    }
    .to_le_bytes();
    for (at, value) in [(PRESSED_PRESS_OFFSET, 0), (PRESSED_PRESS_OFFSET, 4)] {
        let mut bad = good;
        bad[at] = value;
        assert_eq!(
            WindowEvent::from_bytes(&bad),
            Err(Errno::OutOfRange),
            "{value}"
        );
    }
    let mut no_slot = good;
    put_u64(&mut no_slot, PRESSED_SLOT_OFFSET, 0);
    assert_eq!(WindowEvent::from_bytes(&no_slot), Err(Errno::OutOfRange));
    for at in [
        PRESSED_PRESS_OFFSET + 1,
        PRESSED_END,
        WindowEvent::WIRE_LEN - 1,
    ] {
        let mut spare = good;
        spare[at] = 1;
        assert_eq!(
            WindowEvent::from_bytes(&spare),
            Err(Errno::BadMagic),
            "{at}"
        );
    }
    let mut windowed = good;
    put_u64(&mut windowed, 8, 4);
    assert_eq!(WindowEvent::from_bytes(&windowed), Err(Errno::OutOfRange));
}

#[test]
fn a_packed_picture_s_scanlines_lie_end_to_end() {
    let picture = HostedPicture::packed(34, 20).expect("a scanline fits the wire");
    assert_eq!(
        picture,
        HostedPicture {
            shm_handle: 0,
            width_px: 34,
            height_px: 20,
            stride_bytes: 34 * 4,
            format: DisplayFormat::Bgra8888,
        }
    );
    let widest = u32::MAX / 4;
    assert_eq!(
        HostedPicture::packed(widest, 1).map(|picture| picture.stride_bytes),
        Some(widest * 4)
    );
    assert_eq!(HostedPicture::packed(widest + 1, 1), None);
}
