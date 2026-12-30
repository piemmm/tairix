use super::*;

const TAKE: WindowRequest = WindowRequest::TakeFrames {
    window_id: 0x51_0009,
};
const RETURN: WindowRequest = WindowRequest::ReturnFrames {
    window_id: 0x51_0009,
    set: 7,
};

fn encoded(request: &WindowRequest) -> ([u8; RETURN_FRAMES_WIRE_LEN], usize) {
    let mut out = [0u8; RETURN_FRAMES_WIRE_LEN];
    let len = request.encode(&mut out).expect("encodes");
    (out, len)
}

#[test]
fn the_requests_name_a_window_and_the_set_given_back() {
    for request in [TAKE, RETURN] {
        let (bytes, len) = encoded(&request);
        assert_eq!(WindowRequest::from_bytes(&bytes[..len]), Ok(request));
        assert!(WindowRequest::from_bytes(&bytes[..len - 1]).is_err());
        let mut nameless = bytes;
        nameless[8..16].fill(0);
        assert_eq!(
            WindowRequest::from_bytes(&nameless[..len]),
            Err(Errno::OutOfRange)
        );
    }
    let (mut bytes, len) = encoded(&RETURN);
    bytes[16..24].fill(0);
    assert_eq!(
        WindowRequest::from_bytes(&bytes[..len]),
        Err(Errno::OutOfRange),
        "no set is numbered zero"
    );
}

#[test]
fn the_events_round_trip_and_carry_nothing_more() {
    for (event, end) in [
        (WindowEvent::FramesOffered { window_id: 9 }, 16),
        (
            WindowEvent::FramesTaken {
                window_id: 9,
                set: u64::MAX,
            },
            24,
        ),
    ] {
        let bytes = event.to_le_bytes();
        assert_eq!(WindowEvent::from_bytes(&bytes), Ok(event));
        assert_eq!(event.window_id(), Some(9));
        assert_eq!(event.on_show(), None);
        for at in end..WindowEvent::WIRE_LEN {
            let mut dirty = bytes;
            dirty[at] = 1;
            assert_eq!(
                WindowEvent::from_bytes(&dirty),
                Err(Errno::BadMagic),
                "{at}"
            );
        }
    }
    let mut setless = WindowEvent::FramesTaken {
        window_id: 9,
        set: 1,
    }
    .to_le_bytes();
    setless[16..24].fill(0);
    assert_eq!(WindowEvent::from_bytes(&setless), Err(Errno::OutOfRange));
}

#[test]
fn a_reply_names_every_frame_or_refuses() {
    let lent = LentRegions {
        set: 3,
        stride_bytes: 7680,
        regions: [0x9_0000_0001, 0x9_0000_0002, 0x9_0000_0003],
    };
    let good = encode_lent_regions_reply(Ok(lent));
    assert_eq!(decode_lent_regions_reply(&good), Ok(lent));
    for refused in [Errno::Busy, Errno::NotSupported, Errno::NotFound] {
        let reply = encode_lent_regions_reply(Err(refused));
        assert_eq!(decode_lent_regions_reply(&reply), Err(refused));
    }
    assert_eq!(
        decode_lent_regions_reply(&good[..WINDOW_LENT_REPLY_LEN - 1]),
        Err(Errno::BufferTooSmall)
    );
    let zeroed = |at: usize, len: usize| {
        let mut broken = good;
        broken[at..at + len].fill(0);
        decode_lent_regions_reply(&broken)
    };
    assert_eq!(zeroed(4, 4), Err(Errno::LengthOutOfRange));
    for at in [8, 16, 24, 32] {
        assert_eq!(zeroed(at, 8), Err(Errno::OutOfRange), "{at}");
    }
}
