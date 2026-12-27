use alloc::vec::Vec;

use super::*;
use crate::gpu_model::Model;

/// The core the tests' backends are made over.
pub(crate) const CORE: Core = Core {
    qpus: crate::model::QPUS,
    vpm_bytes: crate::regs::vpm_bytes(crate::gpu_model::CORE_IDENT1),
};

/// A backend over a model, and a context of it that may allocate `limit`
/// bytes.
pub(crate) fn backend(limit: u64) -> (V3d<Model>, Arc<V3dContext<Model>>) {
    let model = Model::new();
    let programs = OwnPrograms::compile(&model, CORE).expect("the driver's own programs");
    let (backend, _) = V3d::new(model, CORE, programs);
    let context = Arc::new(backend.create_context(limit).expect("a context").0);
    (backend, context)
}

/// A context asks for three blocks of the largest carve within what its
/// limit leaves past what it keeps: two whole ones above the block holding
/// address 0, within what the GPU addresses, one of them holding the arena
/// and the driver's own programs together. What it keeps is subtracted as it
/// is charged, its bytes, so the largest allocation the limit leaves has its
/// block.
#[test]
fn a_context_reaches_two_whole_blocks_of_its_largest_carve() {
    const MIB: u64 = 1 << 20;
    let page = PAGE_SIZE as u64;
    for programs in [0, 1, 70 << 10, 300 << 10] {
        let kept = kept_bytes(programs);
        let carved = u64::from(ARENA_BYTES) + programs;
        let arena = u64::from(ARENA_BYTES)
            .next_multiple_of(page)
            .next_power_of_two();
        assert!(
            kept >= arena + programs,
            "{programs}: each a block of its own"
        );
        for limit in [
            0,
            1,
            kept,
            kept + 1,
            kept + page,
            MIB,
            MIB + kept,
            MIB + kept + 1,
            40 * MIB,
            64 * MIB + kept,
            MAX_ALLOCATION_BYTES,
            MAX_ALLOCATION_BYTES + kept,
            u64::MAX,
        ] {
            let reach = reach(limit, (carved, kept));
            let largest = limit
                .saturating_sub(carved)
                .min(MAX_ALLOCATION_BYTES)
                .next_power_of_two();
            let block = largest.max(kept.next_power_of_two());
            assert!(
                block >= kept,
                "{limit}: the arena and the programs share a block"
            );
            let whole = (1..reach / block)
                .filter(|slot| (slot + 1) * block <= reach)
                .count();
            assert!(whole >= 2, "{limit}: {reach} holds {whole} of {block}");
            assert!(
                reach <= DEVICE_ADDRESSES,
                "{limit}: past the GPU's addresses"
            );
        }
        assert_eq!(
            reach(0, (carved, kept)),
            3 * kept.next_power_of_two(),
            "what it keeps"
        );
        assert_eq!(
            reach(u64::MAX, (carved, kept)),
            LARGEST_BLOCK_SLOTS * MAX_ALLOCATION_BYTES,
            "the largest allocation's"
        );
    }
    let (carved, kept) = (MIB + page, 2 * MIB);
    assert_eq!(
        reach(4 * MIB + carved, (carved, kept)),
        12 * MIB,
        "what it carves left out"
    );
    assert_eq!(
        reach(4 * MIB + carved + 1, (carved, kept)),
        24 * MIB,
        "a block more"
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
    let (backend, context) = backend(4 << 20);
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

impl<P: Platform> Work<P> {
    /// How many things let go, and contexts gone, are yet to be given back.
    pub(crate) fn waiting(&self) -> usize {
        let let_go = self.let_go.values().map(|let_go| let_go.released.len());
        let_go.sum::<usize>() + self.retiring.len()
    }
}

/// Letting memory go, and its context after it, asks the heap for nothing however
/// much goes before the engine steps: room for each is had as it is made. It comes
/// back a thing at a time, each context's in turn but for one that may have none
/// back yet or has let none go by the moment asked for, and a context is gone with
/// the last of its own.
#[test]
fn what_is_let_go_asks_the_heap_for_nothing_and_comes_back_in_turn() {
    let (backend, first) = backend(64 << 20);
    let second = backend.create_context(64 << 20).expect("a context").0;
    let second = Arc::new(second);
    let ids = [first.id, second.id];
    let made = |context: &Arc<V3dContext<Model>>, count: usize| {
        let memory = || backend.allocate(context, 0, 4096).expect("memory").0;
        core::iter::repeat_with(memory)
            .take(count)
            .collect::<Vec<_>>()
    };
    let held = (made(&first, 5), made(&second, 3));
    tairix_fuzzseed::meter::refusing_after(0, || drop((held, first, second)));
    let left = |work: &Work<Model>| {
        let of = |id| work.let_go.get(id).map_or(0, |of| of.released.len());
        ids.map(of)
    };
    let mut work = backend.shared.work.lock();
    assert_eq!((left(&work), work.waiting()), ([5, 3], 8));
    let last = work.last_let_go();
    assert!(work.next_let_go(last, |_| false).is_none());
    // The first's five were let go before the second's.
    let past = [last - 3, last - 2, last - 2].map(|by| {
        let other = |id| id != ids[0];
        (work.waits(ids[1], by), work.next_let_go(by, other))
    });
    let went = past
        .each_ref()
        .map(|(waits, let_go)| (*waits, let_go.is_some()));
    assert_eq!(went, [(false, false), (true, true), (false, false)]);
    assert_eq!(left(&work), [5, 2]);
    drop(work);
    drop(past);
    for next in [[4, 2], [4, 1], [3, 1], [3, 0], [2, 0], [1, 0], [0, 0]] {
        let let_go = backend.shared.work.lock().next_let_go(last, |_| true);
        assert_eq!(left(&backend.shared.work.lock()), next);
        // Without the lock, which its context's end takes.
        drop(let_go);
    }
    let work = backend.shared.work.lock();
    let gone: Vec<_> = work.retiring.iter().map(|gone| gone.id).collect();
    assert_eq!(gone, [ids[1], ids[0]]);
    assert_eq!(work.waiting(), 2, "each to be ended");
}
