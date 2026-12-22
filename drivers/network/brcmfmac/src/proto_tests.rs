use alloc::vec::Vec;

use super::*;

/// An event frame of `code` carrying `data`, as the processor sends it.
pub fn event_frame(code: u32, status: u32, reason: u32, flags: u16, data: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![0u8; EVENT_HEADER_LEN];
    out[12..14].copy_from_slice(&0x886Cu16.to_be_bytes());
    out[14..16].copy_from_slice(&0x8001u16.to_be_bytes());
    out[19..22].copy_from_slice(&[0x00, 0x10, 0x18]);
    out[22..24].copy_from_slice(&1u16.to_be_bytes());
    out[26..28].copy_from_slice(&flags.to_be_bytes());
    out[28..32].copy_from_slice(&code.to_be_bytes());
    out[32..36].copy_from_slice(&status.to_be_bytes());
    out[36..40].copy_from_slice(&reason.to_be_bytes());
    out[44..48].copy_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    out[48..54].copy_from_slice(&[2, 0, 0, 0, 0, 7]);
    out.extend_from_slice(data);
    out
}

#[test]
fn a_command_and_its_response_carry_the_id() {
    let mut head = [0u8; DCMD_HEADER_LEN];
    encode_dcmd(&mut head, SET_VAR, 12, true, 0x1234);
    assert_eq!(&head[..4], &SET_VAR.to_le_bytes());
    assert_eq!(&head[4..8], &12u32.to_le_bytes());
    assert_eq!(&head[8..12], &(0x1234_0002u32).to_le_bytes());
    let mut frame = head.to_vec();
    frame.extend_from_slice(b"value");
    let response = decode_response(&frame).unwrap();
    assert_eq!(
        (response.id, response.cmd, response.refusal),
        (0x1234, SET_VAR, None)
    );
    assert_eq!(response.payload, b"value");
    frame[8] |= 0x01;
    frame[12..16].copy_from_slice(&(-23i32).to_le_bytes());
    assert_eq!(
        decode_response(&frame).unwrap().refusal,
        Some(bcme::UNSUPPORTED)
    );
    assert_eq!(decode_response(&frame[..15]), None);
}

#[test]
fn a_data_frame_header_is_checked_and_stripped() {
    let mut head = [0u8; BDC_HEADER_LEN];
    encode_bdc(&mut head, 7);
    assert_eq!(head, [0x20, 7, 0, 0]);
    let mut frame = head.to_vec();
    frame.extend_from_slice(b"ethernet");
    assert_eq!(decode_bdc(&frame), Some(b"ethernet".as_slice()));
    let mut padded = alloc::vec![0x20, 0, 0, 1, 0xAA, 0xAA, 0xAA, 0xAA];
    padded.extend_from_slice(b"frame");
    assert_eq!(
        decode_bdc(&padded),
        Some(b"frame".as_slice()),
        "the signal words skipped"
    );
    assert_eq!(decode_bdc(&[0x10, 0, 0, 0, 1]), None, "another version");
    assert_eq!(decode_bdc(&[0x20, 0, 1, 0, 1]), None, "another interface");
    assert_eq!(decode_bdc(&[0x20, 0, 0, 0]), None, "no frame");
    assert_eq!(
        decode_bdc(&[0x20, 0, 0, 9, 1]),
        None,
        "an offset past the frame"
    );
}

#[test]
fn an_event_is_decoded_and_its_length_held_to_the_frame() {
    let frame = event_frame(event::LINK, 0, 3, FLAG_LINK, b"data");
    let event = decode_event(&frame).unwrap();
    assert_eq!(event.code, event::LINK);
    assert_eq!(event.flags, FLAG_LINK);
    assert_eq!(event.reason, 3);
    assert_eq!(event.addr, [2, 0, 0, 0, 0, 7]);
    assert_eq!(event.data, b"data");
    let mut long = frame.clone();
    long[44..48].copy_from_slice(&5u32.to_be_bytes());
    assert_eq!(decode_event(&long), None, "data past the frame");
    let mut foreign = frame.clone();
    foreign[21] = 0x19;
    assert_eq!(decode_event(&foreign), None, "another vendor");
    let mut other = frame;
    other[12] = 0x08;
    assert_eq!(decode_event(&other), None, "another ethertype");
}

#[test]
fn a_variable_is_its_name_a_nul_and_its_value() {
    let mut out = [0u8; 16];
    let len = encode_iovar(&mut out, "mpc", &1u32.to_le_bytes()).unwrap();
    assert_eq!(&out[..len], b"mpc\0\x01\0\0\0");
    assert_eq!(
        encode_iovar(&mut out[..4], "mpc", &[1]),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn the_event_mask_sets_one_bit_per_code() {
    let mask = event_mask(&[0, 16, event::EXT_AUTH_REQ, 999]);
    assert_eq!(mask.len(), 25);
    assert_eq!(mask[0], 0x01);
    assert_eq!(mask[2], 0x01);
    assert_eq!(mask[23], 1 << 3);
    assert_eq!(
        mask.iter().map(|b| b.count_ones()).sum::<u32>(),
        3,
        "a code past the mask is ignored"
    );
}

#[test]
fn firmware_refusals_become_errnos() {
    assert_eq!(firmware_errno(bcme::UNSUPPORTED), Errno::NotSupported);
    assert_eq!(firmware_errno(bcme::NOT_ASSOCIATED), Errno::NotConnected);
    assert_eq!(firmware_errno(-1), Errno::DeviceFault);
}
