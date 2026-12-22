use super::*;

fn read(function: u8, address: u32) -> IoOp {
    IoOp::Direct(Direct {
        function,
        address,
        write: None,
        read_back: false,
    })
}

fn write(function: u8, address: u32, value: u8) -> IoOp {
    IoOp::Direct(Direct {
        function,
        address,
        write: Some(value),
        read_back: true,
    })
}

fn frames(function: u8, extent: Extent, write: bool) -> IoOp {
    IoOp::Extended(Extended {
        function,
        address: 0x8000,
        write,
        increment: false,
        extent,
        offset: 512,
    })
}

fn round_trip(request: &SdioRequest) {
    let mut out = [0u8; SDIO_MAX_REQUEST];
    let len = request.encode(&mut out).expect("fits");
    assert_eq!(SdioRequest::decode(&out[..len]).as_ref(), Ok(request));
}

#[test]
fn every_request_round_trips() {
    round_trip(&SdioRequest::Facts);
    round_trip(&SdioRequest::AwaitInterrupt);
    round_trip(&SdioRequest::EnableFunction {
        function: 2,
        enable: true,
    });
    round_trip(&SdioRequest::SetBlockSize {
        function: 1,
        size: 64,
    });
    let batch = IoBatch::new(&[
        read(0, 0x08),
        write(1, 0x1000A, 0x5A),
        frames(2, Extent::Blocks(4), true),
        frames(1, Extent::Bytes(4), false),
    ])
    .expect("valid");
    round_trip(&SdioRequest::Transfer(batch));
    let full = [read(1, 0x10000); SDIO_MAX_OPS];
    round_trip(&SdioRequest::Transfer(IoBatch::new(&full).expect("valid")));
}

#[test]
fn function_zero_takes_only_the_writes_the_host_does_not_keep() {
    assert!(common_write_admitted(CCCR_INT_ENABLE, 0x07));
    assert!(common_write_admitted(CCCR_ABORT, 2), "abort function 2");
    assert!(!common_write_admitted(CCCR_ABORT, 0), "abort nothing");
    assert!(!common_write_admitted(CCCR_ABORT, 0b1000), "reset the card");
    assert!(common_write_admitted(0xF2, 0xFF), "vendor-unique");
    for host_kept in [0x02, 0x07, 0x08, 0x12, 0x13, 0x110, 0x111] {
        assert!(!common_write_admitted(host_kept, 0), "{host_kept:#x}");
    }
    assert_eq!(
        write(0, 0x07, 0x02).validate(),
        Err(Errno::PermissionDenied),
        "the bus width is the host's"
    );
    assert_eq!(read(0, 0x07).validate(), Ok(()), "reading it is not");
    assert_eq!(
        frames(0, Extent::Bytes(4), true).validate(),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(frames(0, Extent::Bytes(64), false).validate(), Ok(()));
}

#[test]
fn an_operation_out_of_range_is_refused() {
    assert_eq!(read(8, 0).validate(), Err(Errno::OutOfRange));
    assert_eq!(
        read(1, SDIO_ADDRESS_MAX + 1).validate(),
        Err(Errno::OutOfRange)
    );
    let read_back_without_write = IoOp::Direct(Direct {
        function: 1,
        address: 0,
        write: None,
        read_back: true,
    });
    assert_eq!(read_back_without_write.validate(), Err(Errno::OutOfRange));
    for extent in [
        Extent::Bytes(0),
        Extent::Bytes(SDIO_BYTE_MODE_MAX + 1),
        Extent::Blocks(0),
        Extent::Blocks(SDIO_BLOCK_COUNT_MAX + 1),
    ] {
        assert_eq!(
            frames(1, extent, false).validate(),
            Err(Errno::OutOfRange),
            "{extent:?}"
        );
    }
    let past = IoOp::Extended(Extended {
        offset: u32::try_from(SDIO_BUFFER_LEN).unwrap(),
        ..match frames(1, Extent::Bytes(1), false) {
            IoOp::Extended(extended) => extended,
            IoOp::Direct(_) => unreachable!(),
        }
    });
    assert_eq!(past.validate(), Err(Errno::LengthOutOfRange));
    let straddling = IoOp::Extended(Extended {
        offset: u32::try_from(SDIO_BUFFER_LEN).unwrap() - 4,
        ..match frames(1, Extent::Bytes(8), false) {
            IoOp::Extended(extended) => extended,
            IoOp::Direct(_) => unreachable!(),
        }
    });
    assert_eq!(
        straddling.validate(),
        Err(Errno::LengthOutOfRange),
        "the bytes' end is held to the region, not their start alone"
    );
    assert_eq!(IoBatch::new(&[]), Err(Errno::LengthOutOfRange));
    assert_eq!(
        IoBatch::new(&[read(1, 0); SDIO_MAX_OPS + 1]),
        Err(Errno::LengthOutOfRange)
    );
}

#[test]
fn a_malformed_frame_is_refused() {
    let mut out = [0u8; SDIO_MAX_REQUEST];
    let len = SdioRequest::Facts.encode(&mut out).unwrap();
    let mut bad = out;
    bad[0] ^= 1;
    assert_eq!(SdioRequest::decode(&bad[..len]), Err(Errno::BadMagic));
    let mut bad = out;
    bad[4] = 2;
    assert_eq!(
        SdioRequest::decode(&bad[..len]),
        Err(Errno::AbiVersionUnsupported)
    );
    let mut bad = out;
    bad[6] = 9;
    assert_eq!(SdioRequest::decode(&bad[..len]), Err(Errno::OutOfRange));
    assert_eq!(
        SdioRequest::decode(&out[..=len]),
        Err(Errno::LengthOutOfRange)
    );

    for refused in [
        SdioRequest::EnableFunction {
            function: 0,
            enable: true,
        },
        SdioRequest::SetBlockSize {
            function: 8,
            size: 64,
        },
        SdioRequest::SetBlockSize {
            function: 1,
            size: 0,
        },
    ] {
        assert_eq!(
            refused.encode(&mut out),
            Err(Errno::OutOfRange),
            "no frame the decoder refuses is made: {refused:?}"
        );
    }
    let len = SdioRequest::SetBlockSize {
        function: 1,
        size: 64,
    }
    .encode(&mut out)
    .unwrap();
    let mut bad = out;
    bad[8] = 0;
    assert_eq!(SdioRequest::decode(&bad[..len]), Err(Errno::OutOfRange));
    let mut bad = out;
    put_u16(&mut bad, 10, SDIO_BLOCK_SIZE_MAX + 1);
    assert_eq!(SdioRequest::decode(&bad[..len]), Err(Errno::OutOfRange));

    let batch = IoBatch::new(&[read(1, 4)]).unwrap();
    let len = SdioRequest::Transfer(batch).encode(&mut out).unwrap();
    let mut bad = out;
    bad[12 + 9] = 1;
    assert_eq!(SdioRequest::decode(&bad[..len]), Err(Errno::BadMagic));
    let mut bad = out;
    put_u32(&mut bad, 8, 2);
    assert_eq!(
        SdioRequest::decode(&bad[..len]),
        Err(Errno::LengthOutOfRange)
    );
}

#[test]
fn the_replies_round_trip_and_a_corrupt_one_is_refused() {
    let facts = CardFacts {
        vendor: 0x02d0,
        device: 0xa9a6,
        functions: 3,
        wide_bus: true,
        clock_hz: 50_000_000,
        max_block: [64, 512, 512, 0, 0, 0, 0],
    };
    let mut out = [0u8; SDIO_MAX_REPLY];
    let len = encode_facts_reply(&mut out, &facts).unwrap();
    assert_eq!(decode_facts_reply(&out[..len]), Ok(facts));
    let none = CardFacts {
        functions: 0,
        ..facts
    };
    assert_eq!(
        encode_facts_reply(&mut out, &none),
        Err(Errno::OutOfRange),
        "no frame the decoder refuses is made"
    );
    let mut bad = out;
    bad[REPLY_HEADER_LEN + 4] = 0;
    assert_eq!(decode_facts_reply(&bad[..len]), Err(Errno::BadMagic));

    let mut bytes = [0u8; SDIO_MAX_OPS];
    bytes[0] = 0x43;
    let len = encode_transfer_reply(&mut out, Ok(&bytes)).unwrap();
    assert_eq!(decode_transfer_reply(&out[..len]), Ok(Ok(bytes)));
    let fault = SdioFault {
        at: 2,
        error: Errno::TimedOut,
    };
    let len = encode_transfer_reply(&mut out, Err((fault, &bytes))).unwrap();
    assert_eq!(
        decode_transfer_reply(&out[..len]),
        Ok(Err((fault, bytes))),
        "what the completed operations read is kept"
    );
    let mut bad = out;
    bad[REPLY_HEADER_LEN] = u8::try_from(SDIO_MAX_OPS).unwrap();
    assert_eq!(decode_transfer_reply(&bad[..len]), Err(Errno::BadMagic));
    let mut unknown = out;
    unknown[REPLY_HEADER_LEN + 4..REPLY_HEADER_LEN + 8]
        .copy_from_slice(&(-0x2800_000D_i32).to_le_bytes());
    assert_eq!(
        decode_transfer_reply(&unknown[..len]),
        Err(Errno::BadMagic),
        "a fault naming no error is no fault"
    );

    let len = encode_status(&mut out, Err(Errno::Busy)).unwrap();
    assert_eq!(decode_status(&out[..len]), Err(Errno::Busy));
    let len = encode_status(&mut out, Ok(())).unwrap();
    assert_eq!(decode_status(&out[..len]), Ok(()));
    assert_eq!(decode_status(&out[..=len]), Err(Errno::BadMagic));
}
