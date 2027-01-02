//! Attachments: host-visible memory copied straight into and out of memory of
//! the caller's own, on a device in this process and on one another serves.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::gpu::{GpuOp, GpuRequest, GPU_ATTACHED_MAX, GPU_COPY_MAX, MAX_CLIENT_ATTACHMENTS};

use crate::device_tests::{contents, context, device, memory};
use crate::testing::Loopback;
use crate::{Attachable, Error};

/// Bytes the served tests' device holds.
const MEMORY: u64 = 8 << 20;
/// The served tests' client region.
const REGION: usize = 1 << 20;

/// Memory a loopback grant names. The bytes kept here are not the region's,
/// which the test reads through the loopback as the server's mapping holds
/// them.
struct Granted {
    grant: u64,
    bytes: Vec<u8>,
}

impl Attachable for Granted {
    fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    fn region(&self) -> Option<u64> {
        Some(self.grant)
    }

    // The driver copies through a mapping of its own, which every cache sees.
    fn sync(&mut self, _: usize, _: usize) -> Result<(), Error> {
        Ok(())
    }
}

/// Bytes `0, 1, 2, …` of `len`.
fn counting(len: usize) -> Vec<u8> {
    (0..len)
        .map(|n| u8::try_from(n % 251).expect("small"))
        .collect()
}

#[test]
fn memory_in_this_process_is_copied_straight_into_and_out_of_an_attachment() {
    let (device, _) = device();
    let context = context(&device);
    let memory = memory(&context, 64);
    memory.write(0, &counting(64)).expect("written");
    let mut attached = device.attach(vec![0u8; 32]).expect("attached");
    memory
        .read_into(8, &mut attached, (4, 16))
        .expect("read into it");
    let mut want = vec![0u8; 32];
    want[4..20].copy_from_slice(&counting(64)[8..24]);
    assert_eq!(
        attached.memory(),
        &want,
        "only the bytes named, where named"
    );
    attached.memory_mut()[..8].copy_from_slice(&[0xA5; 8]);
    memory
        .write_from(40, &attached, (0, 8))
        .expect("written from it");
    let held = contents(&memory);
    assert_eq!(held[40..48], [0xA5; 8]);
    assert_eq!(held[..40], counting(64)[..40], "nothing else moved");
}

#[test]
fn a_transfer_past_either_end_is_refused_and_moves_nothing() {
    let (device, _) = device();
    let context = context(&device);
    let memory = memory(&context, 64);
    memory.write(0, &counting(64)).expect("written");
    let mut attached = device.attach(vec![0u8; 16]).expect("attached");
    for (offset, span) in [(0, (8, 9)), (0, (usize::MAX, 2)), (56, (0, 16))] {
        assert_eq!(
            memory.read_into(offset, &mut attached, span),
            Err(Error::OutOfRange),
            "{offset} {span:?}"
        );
        assert_eq!(
            memory.write_from(offset, &attached, span),
            Err(Error::OutOfRange),
            "{offset} {span:?}"
        );
    }
    assert_eq!(attached.memory(), &[0u8; 16]);
    assert_eq!(contents(&memory), counting(64));
}

#[test]
fn an_attachment_of_no_bytes_or_of_another_device_is_refused() {
    let (other, _) = device();
    let (device, _) = device();
    assert_eq!(device.attach(Vec::new()).err(), Some(Error::Empty));
    let context = context(&device);
    let memory = memory(&context, 16);
    let mut foreign = other.attach(vec![0u8; 16]).expect("attached");
    assert_eq!(
        memory.read_into(0, &mut foreign, (0, 4)),
        Err(Error::Foreign)
    );
    assert_eq!(memory.write_from(0, &foreign, (0, 4)), Err(Error::Foreign));
}

#[test]
fn a_served_device_copies_straight_into_and_out_of_the_region_it_maps() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let device = loopback.connect(1, REGION).expect("connected");
    let context = context(&device);
    let memory = memory(&context, 64);
    memory.write(0, &counting(64)).expect("written");
    let grant = loopback.grant(1, 32);
    let mut attached = device
        .attach(Granted {
            grant,
            bytes: vec![0; 32],
        })
        .expect("attached");
    memory
        .read_into(16, &mut attached, (8, 16))
        .expect("read into it");
    let mut held = [0u8; 32];
    loopback.read_region(grant, 0, &mut held);
    let mut want = [0u8; 32];
    want[8..24].copy_from_slice(&counting(64)[16..32]);
    assert_eq!(held, want, "the driver copied into the region it maps");
    loopback.write_region(grant, 0, &[0x5A; 4]);
    memory
        .write_from(60, &attached, (0, 4))
        .expect("written from it");
    assert_eq!(contents(&memory)[60..], [0x5A; 4]);
    assert_eq!(
        memory.read_into(0, &mut attached, (24, 9)),
        Err(Error::OutOfRange),
        "past the attachment's end, checked before the device is asked"
    );
}

/// A copy longer than one request makes crosses as several, each byte landing where it is
/// to, and a request for more is refused: a device's server is on none of them for long.
#[test]
fn a_long_copy_is_several_requests() {
    let loopback = Loopback::new(4 * MEMORY, Arc::new(tairix_parallel::Serial), None);
    let loopback = loopback.expect("served");
    let device = loopback.connect(1, REGION).expect("connected");
    let context = context(&device);
    let len = 2 * GPU_COPY_MAX + 100;
    let memory = memory(&context, len as u64 + 8);
    let grant = loopback.grant(1, len + 4);
    let bytes = vec![0; len + 4];
    let mut attached = device.attach(Granted { grant, bytes }).expect("attached");
    loopback.write_region(grant, 4, &counting(len));
    drop(loopback.take_journal());
    memory.write_from(8, &attached, (4, len)).expect("written");
    memory.read_into(8, &mut attached, (0, len)).expect("read");
    let held = contents(&memory);
    assert!(held[8..] == counting(len) && held[..8] == [0; 8]);
    let mut back = vec![0u8; len];
    loopback.read_region(grant, 0, &mut back);
    assert_eq!(back, counting(len));
    let steps = loopback.take_journal();
    let copies: Vec<_> = steps
        .iter()
        .filter_map(|step| {
            let request = GpuRequest::decode(&step.frame).expect("a frame");
            matches!(request.op, GpuOp::ReadInto | GpuOp::WriteFrom).then_some(request.op)
        })
        .collect();
    assert_eq!(
        copies,
        [[GpuOp::WriteFrom; 3], [GpuOp::ReadInto; 3]].concat()
    );
    // One a byte past the memory's end crosses in no part.
    let mut more = vec![0u8; len + 1];
    for refused in [
        memory.write(8, &more),
        memory.read(8, &mut more),
        memory.write_from(8, &attached, (3, len + 1)),
        memory.read_into(8, &mut attached, (3, len + 1)),
    ] {
        assert_eq!(refused, Err(Error::OutOfRange));
    }
    assert!(loopback.take_journal().is_empty());
}

/// A server maps no more of a grant than the bytes an attachment names, so a
/// large grant cannot be attached past the bound a few bytes at a time; and a
/// grant refused keeps nothing mapped.
#[test]
fn an_attachment_maps_only_the_bytes_it_names() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let device = loopback.connect(1, REGION).expect("connected");
    let larger = loopback.grant(1, 2 * tairix_abi::memory::PAGE_SIZE);
    assert_eq!(
        device
            .attach(Granted {
                grant: larger,
                bytes: vec![0; 8],
            })
            .err(),
        Some(Error::OutOfRange),
        "a grant spanning more pages than the bytes it names"
    );
    assert_eq!(loopback.region_holders(larger), 0, "refused unmapped");
    let half = usize::try_from(GPU_ATTACHED_MAX / 2 + 1).expect("a 64-bit host");
    let first = loopback.grant(1, half);
    let _held = device
        .attach(Granted {
            grant: first,
            bytes: vec![0; half],
        })
        .expect("within the bound");
    let second = loopback.grant(1, half);
    assert_eq!(
        device
            .attach(Granted {
                grant: second,
                bytes: vec![0; half],
            })
            .err(),
        Some(Error::TooLarge),
        "two grants past the bound"
    );
    assert_eq!(loopback.region_holders(second), 0, "nothing kept mapped");
}

/// An attachment's charge is the one taken when it was mapped: accounting
/// under the server's lock never reads a region, where a copy holding that
/// region would stall every other call.
#[test]
fn an_attachment_is_charged_once_when_mapped() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let device = loopback.connect(1, REGION).expect("connected");
    let first = loopback.grant(1, 64);
    let _first = device
        .attach(Granted {
            grant: first,
            bytes: vec![0; 64],
        })
        .expect("attached");
    let read_mapping_it = loopback.region_lengths_read(first);
    let second = loopback.grant(1, 64);
    let _second = device
        .attach(Granted {
            grant: second,
            bytes: vec![0; 64],
        })
        .expect("attached");
    assert_eq!(
        loopback.region_lengths_read(first),
        read_mapping_it,
        "the second attachment's bound counted the first by its charge"
    );
}

#[test]
fn served_attachments_are_bounded_their_own_and_let_go() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let device = loopback.connect(1, REGION).expect("connected");
    assert_eq!(
        device.attach(vec![0u8; 8]).err(),
        Some(Error::Unsupported),
        "memory only this process reaches"
    );
    let theirs = loopback.grant(2, 8);
    assert_eq!(
        device
            .attach(Granted {
                grant: theirs,
                bytes: vec![0; 8],
            })
            .err(),
        Some(Error::Foreign),
        "a grant another process made"
    );
    let past = loopback.grant(1, 8);
    let huge = usize::try_from(GPU_ATTACHED_MAX + 1).expect("a 64-bit host");
    assert_eq!(
        device
            .attach(Granted {
                grant: past,
                bytes: vec![0; huge],
            })
            .err(),
        Some(Error::TooLarge),
        "past the bytes one client may attach"
    );
    let grants: Vec<u64> = (0..MAX_CLIENT_ATTACHMENTS)
        .map(|_| loopback.grant(1, 8))
        .collect();
    let held: Vec<_> = grants
        .iter()
        .map(|&grant| {
            device
                .attach(Granted {
                    grant,
                    bytes: vec![0; 8],
                })
                .expect("within the bound")
        })
        .collect();
    let one_more = loopback.grant(1, 8);
    assert_eq!(
        device
            .attach(Granted {
                grant: one_more,
                bytes: vec![0; 8],
            })
            .err(),
        Some(Error::TooMany)
    );
    assert_eq!(loopback.region_holders(grants[0]), 1, "the server maps it");
    drop(held);
    assert_eq!(
        loopback.region_holders(grants[0]),
        0,
        "let go with its handle"
    );
    let again = device
        .attach(Granted {
            grant: one_more,
            bytes: vec![0; 8],
        })
        .expect("room again");
    drop(loopback.exit(1));
    assert_eq!(
        loopback.region_holders(one_more),
        0,
        "a client's exit lets its attachments go"
    );
    drop(again);
}
