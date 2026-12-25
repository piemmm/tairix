//! `plans/FIX-KHEAP.md` growth-path QEMU exercise: have the kernel heap serve
//! a run of contiguous frames and one no contiguous block can hold, and
//! dereference every page of each.
//!
//! ## Why it lives here rather than in each vertical
//!
//! A run is contiguous frames through the port's direct map, or many physical
//! chunks mapped into one virtually-contiguous run of its kernel remap window.
//! A host test cannot dereference a window address — there is no hardware to
//! map it — so `kernel/core`'s tests drive the growth source's *contract* over
//! a non-allocating page-table double and stop there. What only a guest can
//! prove is that each kind of run is genuinely readable and writable under the
//! live translation root, on each port's own placement.
//!
//! The exercise itself is architecture-neutral: it reaches the hardware only
//! through the heap. So it is one definition here, driven by each port's
//! boot-completed vertical, rather than a copy per port.
//!
//! ## What [`verify`] proves
//!
//! 1. A run of a few pages, which contiguous frames hold, and one longer than
//!    the largest contiguous block, which only the window can hold, are both
//!    served.
//! 2. The heap's capacity rose for each, so its pages really were drawn rather
//!    than squeezed out of what the heap already had.
//! 3. Every page of each run carries back the marker written to it. A
//!    mistranslated leaf, a chunk mapped twice, or a run that overlaps
//!    another allocation all show up as a mismatch.
//! 4. Freeing each gives its frames back, and the assembled one's window
//!    address space with them, unmapped and invalidated.
//! 5. A second round succeeds identically. A teardown that stranded window
//!    address space, leaked its bookkeeping, or left a stale leaf behind
//!    cannot serve the same request twice.
//!
//! The post-free capacity is *reported* rather than asserted: another CPU may
//! legitimately allocate meanwhile, so a byte-exact verdict on it would be a
//! load-dependent one.

#![no_std]
#![deny(missing_docs)]

use core::alloc::{GlobalAlloc, Layout};

use tairix_abi::PAGE_SIZE;
use tairix_kalloc::FreeListAllocator;
use tairix_kernel_mem::MAX_ORDER;
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};

/// Rounds the exercise runs. Two: the second is what proves the first
/// round's teardown left the window reusable.
const ROUNDS: usize = 2;

/// Pages of the run contiguous frames hold.
const CONTIGUOUS_PAGES: usize = 24;

/// Pages of the run only the window can hold.
const ASSEMBLED_PAGES: usize = (1 << MAX_ORDER) + 1;

/// Marker base written once per page. Chosen so a zero page, an all-ones
/// page, and a page holding another allocation's data are all
/// distinguishable from a correctly mapped one.
const MARKER: u64 = 0xA5A5_5A5A_0000_0000;

/// Width of the per-page marker.
const MARKER_BYTES: usize = size_of::<u64>();

const _: () = assert!(PAGE_SIZE >= MARKER_BYTES);

/// Event id for the measured growth record.
pub const KHEAP_GROWTH_MEASURED: EventId = EventId(4380);

/// Event id for the growth-path fault record.
pub const KHEAP_GROWTH_FAULT: EventId = EventId(4381);

/// What the exercise measured, for the QEMU transcript.
///
/// `capacity_bytes` and `used_bytes` are the heap as boot left it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Growth {
    /// Heap capacity before the first run.
    pub capacity_bytes: usize,
    /// Heap bytes live before the first run.
    pub used_bytes: usize,
    /// Heap capacity while the first assembled run was held.
    pub grown_bytes: usize,
    /// Heap capacity after both rounds freed their runs.
    pub settled_bytes: usize,
}

/// Why the growth path failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    /// A run was refused.
    Refused,
    /// A run was served without the capacity rising, so its pages were not
    /// drawn for it and the exercise proves nothing.
    NoGrowth,
    /// A page of a run did not read back its marker.
    Corrupt,
    /// A layout the heap must accept could not be constructed.
    Layout,
}

impl Fault {
    /// Stable label for the transcript.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::NoGrowth => "no_growth",
            Self::Corrupt => "corrupt",
            Self::Layout => "layout",
        }
    }
}

/// Drive the growth path and report what it measured.
///
/// Emits one record on `sink` either way, so the QEMU transcript carries the
/// figures whether the exercise passed or failed; the caller decides how to
/// finish the run.
pub fn verify(heap: &FreeListAllocator, sink: &(dyn Sink + Sync)) -> Result<Growth, Fault> {
    let capacity_bytes = heap.capacity();
    let used_bytes = heap.used();
    let round = || {
        run(heap, CONTIGUOUS_PAGES)
            .and_then(|_| run(heap, ASSEMBLED_PAGES))
            .inspect_err(|fault| report_fault(sink, *fault))
    };
    let grown_bytes = round()?;
    for _ in 1..ROUNDS {
        round()?;
    }
    let measured = Growth {
        capacity_bytes,
        used_bytes,
        grown_bytes,
        settled_bytes: heap.capacity(),
    };
    report(sink, &measured);
    Ok(measured)
}

/// Take a run of `pages` pages, dereference each and free it, answering the
/// heap's capacity while it was held.
fn run(heap: &FreeListAllocator, pages: usize) -> Result<usize, Fault> {
    let before = heap.capacity();
    let len = pages * PAGE_SIZE;
    let layout = Layout::from_size_align(len, 2 * size_of::<usize>()).map_err(|_| Fault::Layout)?;

    // SAFETY: the layout has a non-zero size and a power-of-two alignment.
    let block = unsafe { heap.alloc(layout) };
    if block.is_null() {
        return Err(Fault::Refused);
    }
    let peak = heap.capacity();
    let drawn = peak > before;
    let intact = drawn && scribble_and_verify(block, len);
    // SAFETY: `block` came from this heap with this exact layout, and nothing
    // else holds a reference into it.
    unsafe { heap.dealloc(block, layout) };

    if !drawn {
        return Err(Fault::NoGrowth);
    }
    if !intact {
        return Err(Fault::Corrupt);
    }
    Ok(peak)
}

/// Write a per-page marker across `[block, block + len)`, then read every
/// one back. One marker per page is what distinguishes a per-leaf mapping
/// error; writing whole pages would only re-prove the same leaves.
///
/// The accesses are volatile so the read-back cannot be forwarded from the
/// write, and the marker is moved as its bytes so no alignment beyond the
/// block's own is assumed.
fn scribble_and_verify(block: *mut u8, len: usize) -> bool {
    let pages = len / PAGE_SIZE;
    for page in 0..pages {
        // SAFETY: `page * PAGE_SIZE + MARKER_BYTES <= len` because
        // `PAGE_SIZE >= MARKER_BYTES`, so the write lands inside the block the
        // heap just handed out.
        unsafe {
            block
                .add(page * PAGE_SIZE)
                .cast::<[u8; MARKER_BYTES]>()
                .write_volatile(marker_for(page));
        }
    }
    for page in 0..pages {
        // SAFETY: as for the write above.
        let seen = unsafe {
            block
                .add(page * PAGE_SIZE)
                .cast::<[u8; MARKER_BYTES]>()
                .read_volatile()
        };
        if seen != marker_for(page) {
            return false;
        }
    }
    true
}

/// The marker page `page` must carry.
fn marker_for(page: usize) -> [u8; MARKER_BYTES] {
    (MARKER ^ page as u64).to_ne_bytes()
}

fn report(sink: &(dyn Sink + Sync), measured: &Growth) {
    log(
        sink,
        &Event {
            level: Level::Info,
            id: KHEAP_GROWTH_MEASURED,
            message: "kernel heap drew contiguous and assembled runs and both dereferenced",
            fields: &[
                Field {
                    key: "capacity_bytes",
                    value: FieldValue::UnsignedInt(measured.capacity_bytes as u64),
                },
                Field {
                    key: "used_bytes",
                    value: FieldValue::UnsignedInt(measured.used_bytes as u64),
                },
                Field {
                    key: "grown_bytes",
                    value: FieldValue::UnsignedInt(measured.grown_bytes as u64),
                },
                Field {
                    key: "settled_bytes",
                    value: FieldValue::UnsignedInt(measured.settled_bytes as u64),
                },
            ],
        },
    );
}

fn report_fault(sink: &(dyn Sink + Sync), fault: Fault) {
    log(
        sink,
        &Event {
            level: Level::Error,
            id: KHEAP_GROWTH_FAULT,
            message: "kernel heap growth path failed",
            fields: &[Field {
                key: "fault",
                value: FieldValue::Str(fault.label()),
            }],
        },
    );
}
