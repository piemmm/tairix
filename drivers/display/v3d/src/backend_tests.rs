use super::*;

/// A context asks for three blocks of the largest carve within what its
/// limit leaves past the arena: two whole ones above the block holding
/// address 0, within what the GPU addresses.
#[test]
fn a_context_reaches_two_whole_blocks_of_its_largest_carve() {
    const MIB: u64 = 1 << 20;
    let page = PAGE_SIZE as u64;
    let arena = u64::from(ARENA_BYTES);
    for limit in [
        0,
        1,
        arena,
        arena + 1,
        arena + page,
        MIB,
        MIB + arena,
        MIB + arena + 1,
        40 * MIB,
        64 * MIB + arena,
        MAX_ALLOCATION_BYTES,
        MAX_ALLOCATION_BYTES + arena,
        u64::MAX,
    ] {
        let reach = reach(limit);
        let largest = limit
            .saturating_sub(arena)
            .min(MAX_ALLOCATION_BYTES)
            .next_power_of_two();
        let block = largest.max(arena.next_power_of_two());
        let whole = (1..reach / block)
            .filter(|slot| (slot + 1) * block <= reach)
            .count();
        assert!(whole >= 2, "{limit}: {reach} holds {whole} of {block}");
        assert!(
            reach <= DEVICE_ADDRESSES,
            "{limit}: past the GPU's addresses"
        );
    }
    assert_eq!(reach(0), 3 * arena.next_power_of_two(), "the arena's block");
    assert_eq!(reach(MIB + arena), 3 * MIB, "the arena left out");
    assert_eq!(reach(MIB + arena + 1), 6 * MIB, "a block more");
    assert_eq!(
        reach(u64::MAX),
        LARGEST_BLOCK_SLOTS * MAX_ALLOCATION_BYTES,
        "the largest allocation's"
    );
}

/// A refusal past the memory the driver's process may hold is the host's
/// refusal of memory, and one naming a domain or grant let go loses the
/// context.
#[test]
fn a_refusal_is_answered_as_the_seam_names_it() {
    assert_eq!(error(DriverError::OutOfMemory), Error::OutOfMemory);
    assert_eq!(error(DriverError::NoSpace), Error::OutOfMemory);
    assert_eq!(error(DriverError::OutOfRange), Error::OutOfMemory);
    assert_eq!(error(DriverError::LengthOutOfRange), Error::TooLarge);
    assert_eq!(error(DriverError::NotFound), Error::Lost(Loss::Fault));
    assert_eq!(error(DriverError::DeviceFault), Error::Lost(Loss::Fault));
    assert_eq!(error(DriverError::DeviceOffline), Error::Lost(Loss::Fault));
    assert_eq!(error(DriverError::Unsupported), Error::Unsupported);
}

/// Memory is written and read within its carve, and a range past it is
/// answered as one.
#[test]
fn memory_is_reached_only_within_its_carve() {
    let (backend, _) = V3d::new(crate::gpu_model::Model::new(), crate::model::QPUS);
    let context = Arc::new(backend.create_context(4 << 20).expect("a context").0);
    let (memory, _) = backend.allocate(&context, 0, 100).expect("memory");
    backend.write(&memory, 96, &[7; 4]).expect("its last bytes");
    let mut out = [0; 4];
    backend.read(&memory, 96, &mut out).expect("read back");
    assert_eq!(out, [7; 4]);
    let past = memory.carve().expect("its carve").len() as u64;
    assert_eq!(backend.write(&memory, past, &[1]), Err(Error::OutOfRange));
    assert_eq!(
        backend.read(&memory, past - 1, &mut out),
        Err(Error::OutOfRange)
    );
    assert_eq!(
        backend.write(&memory, u64::MAX, &[1]),
        Err(Error::OutOfRange)
    );
}
