//! A client's own memory as memory of a context: written by the device where
//! it lies, read by its processes once it is settled, and used for nothing but
//! transfers.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::ShareTerms;

use crate::device_tests::{context, device, memory, SECOND};
use crate::testing::{Granted, Loopback, CACHE_LINE};
use crate::{
    AllocationDesc, Buffer, BufferDesc, BufferUsage, ClientMemory, CommandBuffer, Context,
    ContextDesc, CopyRegion, Error, Extent3d, Format, ImageDesc, ImageDimension, ImageUsage,
    MemoryProperties, MemoryType, Submission,
};

/// Bytes the served device's machine holds.
const MACHINE: u64 = 8 << 20;
/// The client's channel region.
const CHANNEL: usize = 1 << 20;
/// The process whose region it is.
const CLIENT: u8 = 1;
/// Its bytes: not whole pages.
const LEN: usize = 5000;

/// A device that maps its clients' memory, and a context of `CLIENT`'s on it.
fn served() -> (Arc<Loopback>, Context) {
    let loopback = Loopback::mapping_clients(MACHINE).expect("served");
    let device = loopback.connect(CLIENT, CHANNEL).expect("connected");
    let context = context(&device);
    (loopback, context)
}

fn region(loopback: &Arc<Loopback>, proc: u8) -> Granted {
    Granted::new(loopback, proc, LEN)
}

/// What the region's processes read of it.
fn held(region: &ClientMemory<Granted>, loopback: &Loopback, grant: u64) -> Vec<u8> {
    assert_eq!(region.allocation().size(), LEN as u64);
    let mut held = vec![0; LEN];
    loopback.read_region(grant, 0, &mut held);
    held
}

/// Copy `region` from `from` to `to` and wait for it.
fn copy(context: &Context, (from, to): (&Buffer, &Buffer), region: CopyRegion) {
    let mut commands = context.command_buffer();
    commands.copy_buffer(from, to, &[region]).expect("recorded");
    submit(context, &commands);
}

/// Run `commands` and wait for them.
fn submit(context: &Context, commands: &CommandBuffer) {
    let queue = context.queue(0, 0).expect("a queue");
    let submission = Submission {
        command_buffers: &[commands],
        waits: &[],
        signals: &[],
        deadline: SECOND,
    };
    let fence = queue.submit(&submission).expect("submitted");
    fence.wait(SECOND).expect("done");
}

/// A buffer over the whole of `size` bytes of `allocation`, used as `usage`.
fn over(
    context: &Context,
    allocation: &crate::Allocation,
    usage: BufferUsage,
) -> Result<Buffer, Error> {
    context.create_buffer(
        allocation,
        &BufferDesc {
            offset: 0,
            size: allocation.size(),
            usage,
        },
    )
}

/// Where the device writes, in whole lines, and how much of it.
const AT: usize = 8 * CACHE_LINE;
const COPIED: usize = 60 * CACHE_LINE;

/// The device writes the client's memory where it lies: what it wrote is what
/// every process mapping it reads once that much is settled, and no more is;
/// and what they write is what it reads, once that is.
#[test]
fn a_device_writes_a_client_s_memory_where_it_lies() {
    let (loopback, context) = served();
    let mine = region(&loopback, CLIENT);
    let grant = mine.grant();
    let mapped = context.map_client(mine).map_err(|(error, _)| error);
    let mut mapped = mapped.expect("mapped");
    let staging = memory(&context, 4096);
    let pattern: Vec<u8> = (1..=251).cycle().take(4096).collect();
    staging.write(0, &pattern).expect("written");
    let from = over(&context, &staging, BufferUsage::TRANSFER_SRC).expect("a buffer");
    let to = over(&context, mapped.allocation(), BufferUsage::CLIENT).expect("a buffer");
    let span = CopyRegion {
        src_offset: 0,
        dst_offset: AT as u64,
        size: COPIED as u64,
    };
    copy(&context, (&from, &to), span);
    assert_eq!(
        held(&mapped, &loopback, grant),
        vec![0; LEN],
        "the device went past the caches its processes read through"
    );
    let mut first = [0; 8];
    mapped.read(AT, &mut first).expect("read");
    assert_eq!(first, pattern[..8], "settled before it is read");
    let settled = 16 * CACHE_LINE;
    mapped.settle(AT, settled).expect("settled");
    let mut want = vec![0; LEN];
    want[AT..AT + settled].copy_from_slice(&pattern[..settled]);
    assert_eq!(held(&mapped, &loopback, grant), want, "what was settled");

    let back = memory(&context, 8);
    let into = over(&context, &back, BufferUsage::TRANSFER_DST).expect("a buffer");
    let reads = || {
        let span = CopyRegion {
            src_offset: 0,
            dst_offset: 4,
            size: 4,
        };
        copy(&context, (&to, &into), span);
        let mut read = [0; 8];
        back.read(0, &mut read).expect("read");
        read
    };
    loopback.write_region(grant, 0, &[0xA5; 4]);
    assert_eq!(reads(), [0; 8], "what a process wrote lies in its caches");
    mapped.settle(0, 1).expect("settled");
    assert_eq!(reads(), [0, 0, 0, 0, 0xA5, 0xA5, 0xA5, 0xA5]);

    for (at, len) in [(LEN, 1), (usize::MAX, 2)] {
        assert_eq!(mapped.settle(at, len), Err(Error::OutOfRange));
    }
    mapped.settle(0, LEN).expect("settled");
    want[..4].copy_from_slice(&[0xA5; 4]);
    want[AT..AT + COPIED].copy_from_slice(&pattern[..COPIED]);
    assert_eq!(held(&mapped, &loopback, grant), want);
}

/// Memory is settled a whole cache line at a time: a process that writes in one
/// the device wrote loses what the device wrote of the rest.
#[test]
fn a_line_a_process_wrote_in_is_settled_as_the_process_left_it() {
    let (loopback, context) = served();
    let mine = region(&loopback, CLIENT);
    let grant = mine.grant();
    let mapped = context.map_client(mine).map_err(|(error, _)| error);
    let mut mapped = mapped.expect("mapped");
    let to = over(&context, mapped.allocation(), BufferUsage::CLIENT).expect("a buffer");
    let mut commands = context.command_buffer();
    commands
        .fill_buffer(&to, 0, 2 * CACHE_LINE as u64, 0x1111_1111)
        .expect("recorded");
    submit(&context, &commands);
    loopback.write_region(grant, 10, &[0xA5]);
    mapped.settle(10, CACHE_LINE).expect("both lines");
    let mut want = vec![0; LEN];
    want[10] = 0xA5;
    want[CACHE_LINE..2 * CACHE_LINE].fill(0x11);
    assert_eq!(held(&mapped, &loopback, grant), want);
}

/// A region lent this process for a device alone is named rather than mapped, and
/// written, charged and let go as memory of its own is.
#[test]
fn a_region_lent_for_a_device_alone_is_written_where_it_lies() {
    let (loopback, context) = served();
    let region = loopback.grant(CLIENT, LEN);
    let lent = context.map_lent(region, LEN).expect("mapped");
    assert_eq!(lent.size(), LEN as u64);
    assert_eq!(context.memory_used().allocations, 8192, "two whole pages");
    let to = over(&context, &lent, BufferUsage::TRANSFER_DST).expect("a buffer");
    let mut commands = context.command_buffer();
    commands
        .fill_buffer(&to, 4, 8, 0x1111_1111)
        .expect("recorded");
    submit(&context, &commands);
    loopback.settle_region(region, 0, LEN).expect("settled");
    let mut held = [0; 16];
    loopback.read_region(region, 0, &mut held);
    assert_eq!(held[..4], [0; 4]);
    assert_eq!(held[4..12], [0x11; 8]);
    drop(lent);
    assert_eq!(loopback.region_holders(region), 1, "a buffer over it");
    drop(to);
    assert_eq!(loopback.region_holders(region), 0);

    assert_eq!(
        context.map_lent(region, LEN + 1).err(),
        Some(Error::TooLarge)
    );
    let another = loopback.grant(CLIENT + 1, LEN);
    assert_eq!(context.map_lent(another, LEN).err(), Some(Error::Stale));
}

/// A driver is passed a region on terms that let it do what is asked of it and no
/// more: map one attached, and have its device reach one that is a context's memory.
#[test]
fn a_region_is_passed_on_the_terms_its_use_needs() {
    let loopback = Loopback::mapping_clients(MACHINE).expect("served");
    let device = loopback.connect(CLIENT, CHANNEL).expect("connected");
    let context = context(&device);
    let (attached, mapped) = (region(&loopback, CLIENT), region(&loopback, CLIENT));
    let lent = loopback.grant(CLIENT, LEN);
    let terms = [
        (attached.grant(), ShareTerms::Open),
        (mapped.grant(), ShareTerms::Device),
        (lent, ShareTerms::Device),
    ];
    let _attached = device.attach(attached).expect("attached");
    let _mapped = context
        .map_client(mapped)
        .map_err(|(error, _)| error)
        .expect("mapped");
    let _lent = context.map_lent(lent, LEN).expect("mapped");
    assert_eq!(loopback.passed(), terms);
}

/// A device that cannot reach the memory hands it back, so its client falls
/// back on a copy.
#[test]
fn memory_a_device_cannot_map_is_handed_back() {
    let (loopback, context) = served();
    let refused = |context: &Context, memory: Granted| {
        let grant = memory.grant();
        let (error, memory) = context.map_client(memory).expect_err("refused");
        assert_eq!(memory.grant(), grant, "the same memory");
        error
    };
    let another = region(&loopback, CLIENT + 1);
    assert_eq!(
        refused(&context, another),
        Error::Stale,
        "another process's region"
    );
    let empty = Granted::new(&loopback, CLIENT, 0);
    assert_eq!(refused(&context, empty), Error::Empty);
    let alone = context.map_client(vec![7u8; 16]).expect_err("refused");
    assert_eq!(
        alone,
        (Error::Unsupported, vec![7; 16]),
        "memory only this process reaches"
    );

    let staged = Loopback::new(MACHINE, Arc::new(tairix_parallel::Serial), None).expect("served");
    let connected = staged.connect(CLIENT, CHANNEL).expect("connected");
    assert_eq!(connected.info().client_memory(), None);
    let of_staged = crate::device_tests::context(&connected);
    let sent = staged.take_journal().len();
    assert_eq!(
        refused(&of_staged, region(&staged, CLIENT)),
        Error::Unsupported
    );
    let lent = staged.grant(CLIENT, LEN);
    assert_eq!(
        of_staged.map_lent(lent, LEN).err(),
        Some(Error::Unsupported)
    );
    assert_eq!(
        staged.take_journal().len(),
        0,
        "a device that maps none is not asked ({sent} requests before)"
    );
    let (here, _) = device();
    let of_here = crate::device_tests::context(&here);
    assert_eq!(
        of_here.map_client(vec![7u8; 16]).err(),
        Some((Error::Unsupported, vec![7; 16]))
    );
}

/// Memory a device cannot reach keeps none of its context's room, however often
/// it is asked for.
#[test]
fn a_refused_mapping_keeps_no_room() {
    let (loopback, context) = served();
    loopback.put_out_of_reach();
    let ask = || {
        let (error, _) = context
            .map_client(region(&loopback, CLIENT))
            .expect_err("refused");
        assert_eq!(error, Error::Unsupported);
    };
    ask();
    let kept = context.memory_used();
    (0..100).for_each(|_| ask());
    assert_eq!(context.memory_used(), kept);
}

/// It is memory for transfers alone: never read or written by the CPU through
/// the device, bound to a shader, drawn into, allocated, or handed on.
#[test]
fn a_client_s_memory_is_only_transferred() {
    let (loopback, context) = served();
    let mapped = context
        .map_client(region(&loopback, CLIENT))
        .map_err(|(error, _)| error)
        .expect("mapped");
    let memory = mapped.allocation();
    for usage in [
        BufferUsage::UNIFORM,
        BufferUsage::STORAGE,
        BufferUsage::VERTEX,
        BufferUsage::INDEX,
        BufferUsage::INDIRECT,
        BufferUsage::CLIENT.with(BufferUsage::STORAGE_TEXEL),
    ] {
        assert_eq!(
            over(&context, memory, usage).err(),
            Some(Error::Usage),
            "{usage:?}"
        );
    }
    for usage in [
        BufferUsage::TRANSFER_SRC,
        BufferUsage::TRANSFER_DST,
        BufferUsage::CLIENT,
    ] {
        assert!(over(&context, memory, usage).is_ok(), "{usage:?}");
    }
    assert_eq!(memory.write(0, &[1]), Err(Error::NotHostVisible));
    assert_eq!(memory.read(0, &mut [0]), Err(Error::NotHostVisible));
    assert_eq!(memory.export().err(), Some(Error::Usage));
    let own = crate::device_tests::memory(&context, 64);
    assert!(own.export().is_ok(), "as memory of the device's own is");
    assert_eq!(
        context
            .allocate(&AllocationDesc {
                size: 64,
                memory_type: memory.memory_type(),
            })
            .err(),
        Some(Error::NoSuchMemoryType)
    );
    let picture = ImageDesc {
        dimension: ImageDimension::D2,
        format: Format::Rgba8Unorm,
        extent: Extent3d {
            width: 4,
            height: 4,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage: ImageUsage::TRANSFER_DST,
    };
    assert_eq!(
        context.create_image(memory, 0, &picture).err(),
        Some(Error::Usage)
    );
}

/// It is charged as the allocation it stands in for is, whole pages of it, and
/// let go once the last buffer over it is.
#[test]
fn a_client_s_memory_is_charged_and_held_as_an_allocation_is() {
    let (loopback, context) = served();
    let before = context.memory_used();
    let mine = region(&loopback, CLIENT);
    let grant = mine.grant();
    let mapped = context
        .map_client(mine)
        .map_err(|(error, _)| error)
        .expect("mapped");
    assert_eq!(context.memory_used().allocations, 8192, "two whole pages");
    assert_eq!(loopback.region_holders(grant), 1);
    let buffer = over(&context, mapped.allocation(), BufferUsage::TRANSFER_DST).expect("a buffer");
    drop(mapped);
    assert_eq!(
        loopback.region_holders(grant),
        1,
        "a buffer over it keeps it"
    );
    drop(buffer);
    assert_eq!(loopback.region_holders(grant), 0);
    assert_eq!(context.memory_used().allocations, before.allocations);

    let device = loopback.connect(CLIENT + 1, CHANNEL).expect("connected");
    let limit = before.total() + 8191;
    let short = device
        .create_context(&ContextDesc {
            memory_limit: Some(limit),
        })
        .expect("a context");
    let theirs = region(&loopback, CLIENT + 1);
    let grant = theirs.grant();
    assert_eq!(
        short.map_client(theirs).err().map(|(error, _)| error),
        Some(Error::OverLimit)
    );
    assert_eq!(loopback.region_holders(grant), 0, "nothing left mapped");
    assert_eq!(short.memory_used().allocations, 0);
}

/// Memory of `properties`, on the only heap.
const fn of(properties: MemoryProperties) -> MemoryType {
    MemoryType {
        heap: 0,
        properties,
    }
}

/// The CPU's memory is what it reaches coherently, wherever a device lists it:
/// none it keeps to itself, none that must be flushed, and no client's own.
#[test]
fn the_cpus_memory_is_the_first_it_reaches_coherently() {
    let mut info = crate::software::info(MACHINE).expect("a description");
    let coherent = info.memory_types[0];
    info.memory_types.clear();
    for other in [
        MemoryProperties::CLIENT,
        MemoryProperties::DEVICE_LOCAL,
        MemoryProperties::HOST_VISIBLE,
    ] {
        info.memory_types.try_push(of(other)).expect("room");
        assert_eq!(info.host_memory(), None, "{other:?}");
    }
    info.memory_types.try_push(coherent).expect("room");
    assert_eq!(info.host_memory(), Some(3));
}

/// A device states its clients' memory as that and nothing else.
#[test]
fn a_type_of_clients_memory_is_nothing_else() {
    let mut info = crate::software::info(MACHINE).expect("a description");
    info.memory_types
        .try_push(of(MemoryProperties::CLIENT))
        .expect("room");
    assert_eq!(info.check(), Ok(()));
    assert_eq!(info.client_memory(), Some(1));
    for besides in [
        MemoryProperties::HOST_VISIBLE,
        MemoryProperties::DEVICE_LOCAL,
    ] {
        info.memory_types[1] = of(MemoryProperties::CLIENT.with(besides));
        assert_eq!(info.check(), Err(Error::Malformed), "{besides:?}");
    }
}
