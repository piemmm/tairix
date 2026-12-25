//! Host unit tests for [`FreeListAllocator`].
//!
//! The tests drive the [`GlobalAlloc`] surface directly over a fixture's own
//! page-aligned arena — every allocation under test is served by the
//! allocator itself, never by the process heap — and assert the freeing
//! contract the kernel relies on: disjoint live blocks, reclamation on
//! free, coalescing of adjacent frees back into a single large hole, and
//! survival of sustained allocate/free churn in bounded memory (the
//! property the previous bump allocator lacked).
//!
//! Which tier a test exercises is decided by its layout, exactly as in
//! production. [`BYTE_TIER`] spells a byte-tier size, so a test of block
//! splitting, coalescing, or region growth cannot silently drift onto another.

use super::{
    block_size, class_size, is_run, objects_per_page, slab_class, Arena, FreeListAllocator, HEADER,
    HEAP_BYTES, MIN_BLOCK, MIN_CLASS, REGION_PAGES, SLAB_CLASSES,
};
use core::alloc::{GlobalAlloc, Layout};
use tairix_abi::PAGE_SIZE;

/// An allocation the byte-granular tier serves.
const BYTE_TIER: usize = PAGE_SIZE / 8;

/// An allocator over a fresh, page-aligned, zeroed bootstrap region, which
/// the fixture releases when it goes out of scope.
///
/// The region is heap-allocated rather than held on the test stack: the slab
/// carves whole pages out of it, so a realistic fixture is tens of kilobytes.
/// Page alignment matches the production `.bss` arena, so an over-aligned
/// request is not wasted on a half-aligned tail.
///
/// Released rather than leaked because an interpreted run cannot tell a
/// deliberate leak from a real one.
struct Fixture {
    alloc: FreeListAllocator,
    arena: NonNull<u8>,
    layout: Layout,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the arena came from `alloc_zeroed` under this layout, and
        // the allocator holding pointers into it dies with this value without
        // reading them again.
        unsafe { std::alloc::dealloc(self.arena.as_ptr(), self.layout) };
    }
}

impl core::ops::Deref for Fixture {
    type Target = FreeListAllocator;

    fn deref(&self) -> &FreeListAllocator {
        &self.alloc
    }
}

fn fixture(bytes: usize) -> Fixture {
    let layout = Layout::from_size_align(bytes, PAGE_SIZE).expect("valid arena layout");
    // SAFETY: `bytes` is non-zero in every fixture, so the layout has a
    // non-zero size.
    let arena = NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) }).expect("test arena");
    Fixture {
        // SAFETY: the arena outlives the allocator — this value drops it —
        // and is page-aligned as `FreeListAllocator::new` requires.
        alloc: unsafe { FreeListAllocator::new(arena.as_ptr(), bytes) },
        arena,
        layout,
    }
}

#[test]
fn alloc_hands_out_aligned_disjoint_blocks() {
    let alloc = fixture(1 << 16);
    let layout = Layout::from_size_align(48, 16).unwrap();
    // SAFETY: non-zero layout, fresh allocator.
    let a = unsafe { alloc.alloc(layout) };
    let b = unsafe { alloc.alloc(layout) };
    assert!(!a.is_null() && !b.is_null());
    assert_eq!(a.addr() % 16, 0);
    assert_eq!(b.addr() % 16, 0);
    // Disjoint: the two live blocks do not overlap.
    let (lo, hi) = if a.addr() < b.addr() { (a, b) } else { (b, a) };
    assert!(hi.addr() >= lo.addr() + 48);
}

#[test]
fn free_reclaims_so_the_same_byte_is_reused() {
    let alloc = fixture(1 << 16);
    let layout = Layout::from_size_align(BYTE_TIER, 8).unwrap();
    // SAFETY: non-zero layout.
    let a = unsafe { alloc.alloc(layout) };
    assert!(!a.is_null());
    assert!(alloc.used() >= BYTE_TIER);
    // SAFETY: `a` came from this allocator with `layout`.
    unsafe { alloc.dealloc(a, layout) };
    assert_eq!(alloc.used(), 0, "free must reclaim every byte");
    // The next same-size allocation reuses the freed region (first-fit from
    // the coalesced whole-heap hole returns the same address).
    // SAFETY: non-zero layout.
    let b = unsafe { alloc.alloc(layout) };
    assert_eq!(a, b, "a freed block must be handed back out");
}

#[test]
fn the_peak_is_the_most_ever_handed_out_at_once() {
    let alloc = fixture(1 << 16);
    let layout = Layout::from_size_align(BYTE_TIER, 8).unwrap();
    assert_eq!(alloc.peak_used(), 0);
    // SAFETY: non-zero layout.
    let (a, b) = unsafe { (alloc.alloc(layout), alloc.alloc(layout)) };
    assert!(!a.is_null() && !b.is_null());
    let both = alloc.used();
    assert_eq!(alloc.peak_used(), both);
    // SAFETY: `a` and `b` came from this allocator with `layout`.
    unsafe { alloc.dealloc(a, layout) };
    let one = alloc.used();
    assert!(one < both);
    // SAFETY: non-zero layout.
    let c = unsafe { alloc.alloc(layout) };
    assert_eq!(alloc.used(), both);
    // SAFETY: as above.
    unsafe {
        alloc.dealloc(b, layout);
        alloc.dealloc(c, layout);
    }
    assert_eq!(alloc.used(), 0);
    assert_eq!(alloc.peak_used(), both, "freeing never lowers the peak");
}

#[test]
fn adjacent_frees_coalesce_into_one_large_hole() {
    // A region of exactly three blocks, freed so that the middle one merges
    // with each neighbour in turn: one allocation then takes all of it, which
    // three separate holes could not serve. Both sizes open a size class, so
    // a search finds a block of exactly that size.
    const BLOCK: usize = 640;
    let layout = Layout::from_size_align(BLOCK - HEADER, 8).unwrap();
    let alloc = fixture(3 * BLOCK);
    // SAFETY: non-zero layout.
    let [a, b, c] = [(); 3].map(|()| unsafe { alloc.alloc(layout) });
    assert!(!a.is_null() && !b.is_null() && !c.is_null());
    // SAFETY: non-zero layout.
    assert!(unsafe { alloc.alloc(layout) }.is_null(), "full");
    // SAFETY: each ptr came from this allocator with `layout`.
    unsafe {
        alloc.dealloc(b, layout);
        alloc.dealloc(a, layout);
        alloc.dealloc(c, layout);
    }
    assert_eq!(alloc.used(), 0);
    let span = Layout::from_size_align(3 * BLOCK - HEADER, 8).unwrap();
    assert!(slab_class(span).is_none() && !is_run(span));
    // SAFETY: non-zero layout.
    let whole = unsafe { alloc.alloc(span) };
    assert_eq!(whole, a, "the whole region, from its start");
    // SAFETY: `whole` came from this allocator with `span`.
    unsafe { alloc.dealloc(whole, span) };
}

#[test]
fn the_lock_masks_interrupts_via_the_installed_control() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    // Recording interrupt-control hooks. `disable` returns a sentinel token
    // that `restore` asserts it received back; both bump a monotone counter.
    // A completed allocation then proves the allocator masks interrupts
    // around its lock (`disable` before, `restore` after) — the property that
    // forecloses the single-CPU self-deadlock a plain, non-interrupt-safe
    // allocator lock would suffer when an interrupt handler reenters `alloc`
    // on a CPU already holding the lock.
    //
    // The hooks are crate-global once installed, so every other test thread's
    // allocations run them too. The counters are therefore only ever read as
    // monotone lower bounds against a snapshot this thread took itself, and
    // the pairing is asserted inside `restore` where it cannot race.
    static DISABLES: AtomicUsize = AtomicUsize::new(0);
    static RESTORES: AtomicUsize = AtomicUsize::new(0);
    const TOKEN: usize = 0xC0FF_EE00;

    fn rec_disable() -> usize {
        DISABLES.fetch_add(1, Ordering::Relaxed);
        TOKEN
    }
    fn rec_restore(token: usize) {
        assert_eq!(token, TOKEN, "restore receives the token disable returned");
        RESTORES.fetch_add(1, Ordering::Relaxed);
    }
    fn never_disable() -> usize {
        panic!("a second install must be refused");
    }
    fn never_restore(_token: usize) {
        panic!("a second install must be refused");
    }

    let alloc = fixture(1 << 16);
    let layout = Layout::from_size_align(64, 8).unwrap();

    // Before any hook is installed the lock does not mask (the early-boot /
    // host / wasm32 window, which is single-CPU with interrupts already
    // masked, so no ISR can reenter). This test is the crate's only
    // installer, so nothing else can have raised the counter yet.
    // SAFETY: non-zero layout, fresh allocator.
    let p0 = unsafe { alloc.alloc(layout) };
    assert!(!p0.is_null());
    // SAFETY: `p0` came from this allocator with `layout`.
    unsafe { alloc.dealloc(p0, layout) };
    assert_eq!(
        DISABLES.load(Ordering::Relaxed),
        0,
        "no hook installed: the lock does not mask"
    );

    // Once installed, every lock hold masks then restores interrupts.
    crate::install_irq_control(rec_disable, rec_restore);
    let (d0, r0) = (
        DISABLES.load(Ordering::Relaxed),
        RESTORES.load(Ordering::Relaxed),
    );
    // SAFETY: non-zero layout.
    let p = unsafe { alloc.alloc(layout) };
    assert!(!p.is_null());
    // SAFETY: `p` came from this allocator with `layout`.
    unsafe { alloc.dealloc(p, layout) };

    assert!(
        DISABLES.load(Ordering::Relaxed) >= d0 + 2,
        "the alloc and the dealloc each mask interrupts around the lock"
    );
    assert!(
        RESTORES.load(Ordering::Relaxed) >= r0 + 2,
        "both of this thread's holds restored the prior interrupt state"
    );

    // The control describes the machine, not one heap: an allocator built
    // after the install and never published to any registry is interrupt-safe
    // too. Binding the hooks per instance instead left every heap the install
    // site had not been told about spinning on a plain lock — the
    // self-deadlock the freestanding test bins, which declare their own
    // `#[global_allocator]` and register it nowhere, were still exposed to.
    let unregistered = fixture(1 << 16);
    let (d1, r1) = (
        DISABLES.load(Ordering::Relaxed),
        RESTORES.load(Ordering::Relaxed),
    );
    // SAFETY: non-zero layout, fresh allocator.
    let q = unsafe { unregistered.alloc(layout) };
    assert!(!q.is_null());
    // SAFETY: `q` came from `unregistered` with `layout`.
    unsafe { unregistered.dealloc(q, layout) };
    assert!(
        DISABLES.load(Ordering::Relaxed) >= d1 + 2,
        "an allocator no registry knows about masks interrupts as well"
    );
    assert!(
        RESTORES.load(Ordering::Relaxed) >= r1 + 2,
        "and restores the prior state after each hold"
    );

    // Set-once: a later install is refused rather than swapping the live
    // pair, which could hand a holder mid-hold a `restore` that does not
    // match the `disable` it called. `never_*` panic if reached, and every
    // allocation in the process runs the installed hooks.
    crate::install_irq_control(never_disable, never_restore);
    let d2 = DISABLES.load(Ordering::Relaxed);
    // SAFETY: non-zero layout.
    let r = unsafe { alloc.alloc(layout) };
    assert!(!r.is_null());
    // SAFETY: `r` came from this allocator with `layout`.
    unsafe { alloc.dealloc(r, layout) };
    assert!(
        DISABLES.load(Ordering::Relaxed) >= d2 + 2,
        "the originally installed pair is still the one in force"
    );
}

#[test]
fn alloc_returns_null_when_exhausted_then_recovers_after_free() {
    // Small heap: a handful of blocks, then exhaustion → null (never a
    // panic). Freeing one block lets the next alloc succeed.
    let alloc = fixture(1 << 16);
    let layout = Layout::from_size_align(6 * 1024, 8).unwrap();
    let mut live = alloc::vec::Vec::new();
    loop {
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(layout) };
        if p.is_null() {
            break;
        }
        live.push(p);
    }
    assert!(!live.is_empty(), "some allocations must have succeeded");
    // Exhausted: another alloc is null, not a panic.
    // SAFETY: non-zero layout.
    assert!(unsafe { alloc.alloc(layout) }.is_null());
    // Free one and re-allocate: the freed block is handed back.
    let freed = live.pop().unwrap();
    // SAFETY: `freed` came from this allocator with `layout`.
    unsafe { alloc.dealloc(freed, layout) };
    // SAFETY: non-zero layout.
    let reused = unsafe { alloc.alloc(layout) };
    assert_eq!(reused, freed, "exhaustion recovers after a free");
}

#[test]
fn honours_alignment_above_the_header() {
    let alloc = fixture(1 << 16);
    // Burn a small odd block so the next hole start is not already aligned.
    let small = Layout::from_size_align(BYTE_TIER + 8, 8).unwrap();
    // SAFETY: non-zero layout.
    let _ = unsafe { alloc.alloc(small) };
    let aligned = Layout::from_size_align(BYTE_TIER, 512).unwrap();
    // SAFETY: non-zero layout.
    let p = unsafe { alloc.alloc(aligned) };
    assert!(!p.is_null());
    assert_eq!(p.addr() % 512, 0, "alloc must honour the requested align");
}

#[test]
fn churn_runs_in_bounded_memory() {
    // The defining freeing property: a long allocate/free loop must NOT
    // march `used` upward (the bump allocator's fatal flaw). A pseudo-random
    // mix of allocs and frees over many iterations keeps a bounded working
    // set; `used` returns to zero once everything is freed.
    let alloc = fixture(1 << 16);
    let mut live: alloc::vec::Vec<(*mut u8, Layout)> = alloc::vec::Vec::new();
    let mut rng = tairix_fuzzseed::Prng::new(0x9E37_79B9_7F4A_7C15);
    for _ in 0..5_000 {
        let free = !live.is_empty() && rng.below(2) == 0;
        if free {
            let (p, l) = live.swap_remove(rng.below(live.len()));
            // SAFETY: `p` came from this allocator with `l`.
            unsafe { alloc.dealloc(p, l) };
        } else {
            // Sizes of every tier, so the churn crosses them all.
            let sz = 1
                + rng.below(200)
                + match rng.below(6) {
                    0 => PAGE_SIZE,
                    1 | 2 => BYTE_TIER,
                    _ => 0,
                };
            let layout = Layout::from_size_align(sz, 8).unwrap();
            // SAFETY: non-zero layout.
            let p = unsafe { alloc.alloc(layout) };
            if !p.is_null() {
                // Touch the whole block to catch any overlap with a live one
                // (a double-hand-out would corrupt this write under Miri /
                // the address-disjointness assert below).
                // SAFETY: `p` owns `sz` writable bytes per the alloc contract.
                unsafe { core::ptr::write_bytes(p, 0xAB, sz) };
                live.push((p, layout));
            }
        }
    }
    // Free everything.
    for (p, l) in live.drain(..) {
        // SAFETY: each came from this allocator with its layout.
        unsafe { alloc.dealloc(p, l) };
    }
    // The whole heap is one coalesced hole again: a near-heap-sized
    // allocation succeeds. It can only be served if the slab's retained
    // spare pages came back first, so this is also the reclaim-before-refusal
    // path.
    let big = Layout::from_size_align((1 << 16) - MIN_BLOCK, 8).unwrap();
    // SAFETY: non-zero layout.
    let whole = unsafe { alloc.alloc(big) };
    assert!(
        !whole.is_null(),
        "post-churn heap must coalesce back to one large hole"
    );
    // SAFETY: `whole` came from this allocator with `big`.
    unsafe { alloc.dealloc(whole, big) };
    assert_eq!(alloc.used(), 0, "all memory reclaimed after churn");
}

#[test]
fn allocate_all_memory_then_free_it_all_reclaims_fully_every_round() {
    // The defining long-uptime property an OS allocator must hold: claim
    // *every* byte the heap can serve, release it all, and find the heap
    // exactly as empty and exactly as capacious as before — round after round,
    // with no drift, no stranding, and no leak. A bump allocator fails this on
    // round two; a freeing allocator passes every round identically.
    let alloc = fixture(1 << 16);
    let layout = Layout::from_size_align(64, 8).unwrap();

    let mut first_round_blocks: Option<usize> = None;
    let mut first_round_idle: Option<usize> = None;
    for round in 0..8 {
        if round == 0 {
            assert_eq!(alloc.used(), 0, "the first round starts on an empty heap");
        } else {
            // From the second round on the heap holds nothing but the one
            // page the exercised class keeps back, so the idle figure settles
            // and never drifts upward.
            match first_round_idle {
                None => first_round_idle = Some(alloc.used()),
                Some(idle) => assert_eq!(
                    alloc.used(),
                    idle,
                    "round {round} started holding more than the round before"
                ),
            }
        }
        // Claim every block the heap can serve until it is genuinely
        // exhausted (null, never a panic).
        let mut live = alloc::vec::Vec::new();
        loop {
            // SAFETY: non-zero layout.
            let p = unsafe { alloc.alloc(layout) };
            if p.is_null() {
                break;
            }
            // Touch the whole block so a double-hand-out would corrupt a live
            // neighbour (caught under Miri / by the count check below).
            // SAFETY: `p` owns 64 writable bytes per the alloc contract.
            unsafe { core::ptr::write_bytes(p, 0xCD, 64) };
            live.push(p);
        }
        let blocks = live.len();
        assert!(blocks > 0, "the heap must serve at least one block");
        // Exhausted: a further request fails closed rather than panicking.
        // SAFETY: non-zero layout.
        assert!(unsafe { alloc.alloc(layout) }.is_null());
        // Every round must serve the identical number of blocks: a leak or
        // progressive fragmentation would shrink this on a later round.
        match first_round_blocks {
            None => first_round_blocks = Some(blocks),
            Some(expected) => assert_eq!(
                blocks, expected,
                "round {round} served {blocks} blocks, expected {expected} — \
                 capacity must not drift across rounds"
            ),
        }
        // Release everything.
        for p in live.drain(..) {
            // SAFETY: each `p` came from this allocator with `layout`.
            unsafe { alloc.dealloc(p, layout) };
        }
    }
    // After all the churn the heap has coalesced back to a single hole: a
    // near-heap-sized allocation succeeds, proving no permanent fragmentation
    // and that the slab handed its retained page back rather than refuse.
    let big = Layout::from_size_align((1 << 16) - MIN_BLOCK, 8).unwrap();
    // SAFETY: non-zero layout.
    let whole = unsafe { alloc.alloc(big) };
    assert!(
        !whole.is_null(),
        "the heap must coalesce back to one large hole after every round"
    );
    // SAFETY: `whole` came from this allocator with `big`.
    unsafe { alloc.dealloc(whole, big) };
    assert_eq!(alloc.used(), 0, "every byte reclaimed once the slab drains");
}

#[test]
fn over_aligned_request_is_served_whatever_the_free_block_offset() {
    // Regression: a block start is only `ALIGN`-aligned, so a request aligned
    // *above* `ALIGN` can find its aligned payload sitting a sub-`MIN_BLOCK`
    // distance above the block base — a front remnant too small to become its
    // own free block. The allocator must advance a whole alignment stride and
    // still serve the request rather than skip the block: skipping stranded
    // the entire heap behind one large-but-misaligned hole, failing a
    // 656-byte over-aligned allocation with ~63 MiB free.
    //
    // Which relative offset triggers the stride bump depends on the header and
    // alignment arithmetic, so the whole range of leading offsets is swept
    // instead of one hand-computed case.
    for lead in 0..8usize {
        let alloc = fixture(1 << 16);
        // Push the surviving free block to a range of offsets past the
        // page-aligned base, one of which lands the aligned payload a
        // sub-`MIN_BLOCK` step above the block start.
        let filler = Layout::from_size_align(BYTE_TIER + MIN_BLOCK * lead + 8, 8).unwrap();
        // SAFETY: non-zero layout, fresh allocator.
        let head = unsafe { alloc.alloc(filler) };
        assert!(!head.is_null(), "lead {lead}: filler must be served");

        let over = Layout::from_size_align(BYTE_TIER + 656, 64).unwrap();
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(over) };
        assert!(
            !p.is_null(),
            "lead {lead}: over-aligned request must be served, not skipped"
        );
        assert_eq!(p.addr() % 64, 0, "lead {lead}: alignment honoured");
        // Disjoint from the live filler block.
        assert!(
            p.addr() >= head.addr() + filler.size() || p.addr() + over.size() <= head.addr(),
            "lead {lead}: blocks must not overlap"
        );
        // Freeing both strands nothing: the heap returns fully to empty.
        // SAFETY: each pointer came from this allocator with its layout.
        unsafe {
            alloc.dealloc(p, over);
            alloc.dealloc(head, filler);
        }
        assert_eq!(
            alloc.used(),
            0,
            "lead {lead}: no bytes stranded by the front remnant"
        );
    }
}

// --- Growable-heap tests (the injected `HeapSource`) --------------------

extern crate std;

use super::HeapSource;
use core::ptr::NonNull;

/// A test [`HeapSource`] over a fixed arena: runs of pages, the lowest free
/// first, up to a stated number out at once.
struct MockSource {
    /// Base of the arena every run is derived from. Outside the lock because
    /// it never changes; the bookkeeping that does is inside.
    arena: NonNull<u8>,
    state: std::sync::Mutex<MockState>,
}

// SAFETY: `arena` is only ever read to derive a run's pointer, and which
// bytes each run covers is decided under `state`'s mutex, so no two
// threads are handed the same ones.
unsafe impl Sync for MockSource {}

struct MockState {
    /// Each run out, as its first page and length.
    out: std::vec::Vec<(usize, usize)>,
    /// Runs drawn since the start.
    draws: usize,
    /// The most pages it lets be out at once: past it a draw is refused, as a
    /// machine short of memory refuses one.
    most: usize,
}

/// Bytes of the arena a [`MockSource`] hands runs out of. Ample for the growth
/// tests.
const MOCK_ARENA: usize = 1 << 20;

/// A [`MockSource`]'s arena.
///
/// `static` storage rather than a heap allocation because a source must be
/// `&'static` to install, so nothing could ever free an arena it owned — and
/// a leaked one is what an interpreted run cannot distinguish from a bug.
#[repr(C, align(4096))]
struct MockArena(core::cell::UnsafeCell<[u8; MOCK_ARENA]>);

// The alignment attribute needs a literal, so this pins it to the granule the
// source actually hands pages out at.
const _: () = assert!(align_of::<MockArena>() == PAGE_SIZE);

// SAFETY: the bytes are reached only through raw pointers — by the allocator
// that owns each carve — never as a shared reference, and the source hands no
// two callers the same carve.
unsafe impl Sync for MockArena {}

impl MockArena {
    /// Zeroed arena storage for a `static`.
    ///
    /// A function rather than a `const`, because a `const` holding an
    /// `UnsafeCell` is copied afresh at each use — harmless in a `static`'s
    /// initialiser and a trap anywhere else, so it is not offered as a value.
    // The array is a static's initialiser and so lands in `.bss`; no
    // `MockArena` ever materialises as a local, which is what the stack-array
    // lint is guarding against.
    #[allow(clippy::large_stack_arrays)]
    const fn zeroed() -> Self {
        Self(core::cell::UnsafeCell::new([0; MOCK_ARENA]))
    }

    const fn base(&self) -> NonNull<u8> {
        // SAFETY: a reference is never null, so neither is its cell's pointer.
        unsafe { NonNull::new_unchecked(self.0.get().cast::<u8>()) }
    }
}

/// A [`MockSource`] over its own `static` arena, letting `$most` pages be out
/// at once.
///
/// One static pair per expansion, so two concurrently-running tests never
/// share a source.
macro_rules! mock_source {
    () => {
        mock_source!(MOCK_ARENA / PAGE_SIZE)
    };
    ($most:expr) => {{
        static ARENA: MockArena = MockArena::zeroed();
        static SOURCE: MockSource = MockSource::over(&ARENA, $most);
        &SOURCE
    }};
}

impl MockSource {
    const fn over(arena: &'static MockArena, most: usize) -> Self {
        Self {
            arena: arena.base(),
            state: std::sync::Mutex::new(MockState {
                out: std::vec::Vec::new(),
                draws: 0,
                most,
            }),
        }
    }

    /// Pages handed out and not yet returned.
    fn live_pages(&self) -> usize {
        let s = self.state.lock().unwrap();
        s.out.iter().map(|&(_, pages)| pages).sum()
    }

    /// Runs drawn since the start.
    fn draws(&self) -> usize {
        self.state.lock().unwrap().draws
    }

    /// Whether `ptr` lies in a run this source has out.
    fn issued(&self, ptr: *mut u8) -> bool {
        let page = ptr.addr().wrapping_sub(self.arena.addr().get()) / PAGE_SIZE;
        let s = self.state.lock().unwrap();
        s.out
            .iter()
            .any(|&(first, pages)| (first..first + pages).contains(&page))
    }
}

impl HeapSource for MockSource {
    fn alloc_pages(&self, pages: usize) -> Option<NonNull<u8>> {
        let mut s = self.state.lock().unwrap();
        let live: usize = s.out.iter().map(|&(_, pages)| pages).sum();
        if live + pages > s.most {
            return None;
        }
        s.out.sort_unstable();
        let mut first = 0;
        for &(start, held) in &s.out {
            if start - first >= pages {
                break;
            }
            first = start + held;
        }
        if first + pages > MOCK_ARENA / PAGE_SIZE {
            return None;
        }
        s.out.push((first, pages));
        s.draws += 1;
        // SAFETY: the run lies within the arena, which is one allocation.
        Some(unsafe { self.arena.byte_add(first * PAGE_SIZE) })
    }

    fn free_pages(&self, base: NonNull<u8>, pages: usize) {
        let first = (base.addr().get() - self.arena.addr().get()) / PAGE_SIZE;
        let mut s = self.state.lock().unwrap();
        let at = s.out.iter().position(|&run| run == (first, pages));
        s.out.swap_remove(at.expect("exactly a run that is out"));
    }
}

/// Allocate `layout` from `alloc`, which must serve it, and fill it.
fn take(alloc: &FreeListAllocator, layout: Layout) -> *mut u8 {
    // SAFETY: every layout here has a non-zero size.
    let ptr = unsafe { alloc.alloc(layout) };
    assert!(!ptr.is_null(), "{layout:?} must be served");
    // SAFETY: `ptr` owns `layout.size()` bytes.
    unsafe { ptr.write_bytes(0xA5, layout.size()) };
    ptr
}

/// Free `ptr`, which [`take`] took under `layout`.
fn give(alloc: &FreeListAllocator, ptr: *mut u8, layout: Layout) {
    // SAFETY: `ptr` came from this allocator with this layout, freed once.
    unsafe { alloc.dealloc(ptr, layout) };
}

fn layout(size: usize) -> Layout {
    Layout::from_size_align(size, 8).unwrap()
}

/// A request past a page takes exactly the pages that hold it, with no header,
/// and freeing it gives every one of them back at once.
#[test]
fn a_request_past_a_page_is_whole_pages_given_back_at_once() {
    let alloc = fixture(1 << 16);
    let source = mock_source!();
    alloc.install_source(source);
    let settled = alloc.capacity();
    for size in [
        PAGE_SIZE + 1,
        2 * PAGE_SIZE,
        7 * PAGE_SIZE + 9,
        40 * PAGE_SIZE,
    ] {
        let run = layout(size);
        let ptr = take(&alloc, run);
        assert_eq!(source.live_pages(), size.div_ceil(PAGE_SIZE));
        assert_eq!(ptr.addr() % PAGE_SIZE, 0, "no header before it");
        assert!(source.issued(ptr), "not out of the bootstrap region");
        assert_eq!(alloc.used(), source.live_pages() * PAGE_SIZE);
        give(&alloc, ptr, run);
        assert_eq!((source.live_pages(), alloc.used()), (0, 0), "{size} bytes");
    }
    assert!(alloc.capacity() >= settled);
}

/// The regression this tier exists for: what a cache of large buffers lets go
/// must be memory the machine has again, however many small allocations made
/// between them live on. Sharing a region with one kept all of it.
#[test]
fn a_small_neighbour_never_keeps_a_freed_run() {
    let alloc = fixture(1 << 16);
    let source = mock_source!();
    alloc.install_source(source);
    let (run, small) = (layout(9 * PAGE_SIZE), layout(BYTE_TIER));
    let held: std::vec::Vec<_> = (0..12)
        .map(|_| (take(&alloc, run), take(&alloc, small)))
        .collect();
    let small_only = source.live_pages() - 12 * 9;
    for &(ptr, _) in &held {
        give(&alloc, ptr, run);
    }
    assert_eq!(
        source.live_pages(),
        small_only,
        "every page of every run came back"
    );
    for (_, ptr) in held {
        // SAFETY: still live, and nothing overwrote it.
        assert!((0..BYTE_TIER).all(|at| unsafe { ptr.add(at).read() } == 0xA5));
        give(&alloc, ptr, small);
    }
}

/// Small requests share regions of pages: one draw serves many, and the region
/// they drain is the one kept back, which the next burst takes up again.
#[test]
fn small_requests_share_a_region_and_one_drained_one_is_kept() {
    let alloc = fixture(64);
    let source = mock_source!();
    alloc.install_source(source);
    let small = layout(BYTE_TIER);
    let per_region = REGION_PAGES * PAGE_SIZE / block_size(BYTE_TIER).unwrap();
    for round in 0..3 {
        // Three regions' worth, less what the headers take.
        let live: std::vec::Vec<_> = (0..3 * per_region - 3)
            .map(|_| take(&alloc, small))
            .collect();
        assert_eq!(source.live_pages(), 3 * REGION_PAGES, "round {round}");
        assert_eq!(
            source.draws(),
            3 + 2 * round,
            "the kept region served first"
        );
        for ptr in live {
            give(&alloc, ptr, small);
        }
        assert_eq!(source.live_pages(), REGION_PAGES, "one is kept");
        assert_eq!(alloc.used(), 0);
    }
}

/// An allocate/free cycle at a region's edge draws and returns nothing.
#[test]
fn a_cycle_at_a_region_s_edge_draws_nothing() {
    let alloc = fixture(64);
    let source = mock_source!();
    alloc.install_source(source);
    let small = layout(BYTE_TIER);
    for _ in 0..50 {
        let ptr = take(&alloc, small);
        give(&alloc, ptr, small);
    }
    assert_eq!(source.draws(), 1);
}

/// What the heap keeps back is memory it can still give: a request only the
/// kept region's pages could serve is met with them.
#[test]
fn the_kept_region_and_pages_are_given_back_before_a_refusal() {
    let alloc = fixture(64);
    let source = mock_source!(REGION_PAGES + 1);
    alloc.install_source(source);
    let small = take(&alloc, layout(BYTE_TIER));
    give(&alloc, small, layout(BYTE_TIER));
    let page = take(&alloc, layout(PAGE_SIZE));
    give(&alloc, page, layout(PAGE_SIZE));
    assert_eq!(source.live_pages(), REGION_PAGES + 1, "all kept back");

    let run = layout((REGION_PAGES + 1) * PAGE_SIZE);
    let ptr = take(&alloc, run);
    give(&alloc, ptr, run);
    assert_eq!(source.live_pages(), 0);
}

/// A region an alignment past a page took is not kept: what an idle heap holds
/// is the ordinary region, whatever was asked of it before.
#[test]
fn a_region_past_the_ordinary_size_is_never_kept() {
    let alloc = fixture(64);
    let source = mock_source!();
    alloc.install_source(source);
    let coarse = Layout::from_size_align(16 * PAGE_SIZE, 16 * PAGE_SIZE).unwrap();
    let ptr = take(&alloc, coarse);
    assert!(source.live_pages() > REGION_PAGES);
    give(&alloc, ptr, coarse);
    assert_eq!(source.live_pages(), 0);

    let small = take(&alloc, layout(BYTE_TIER));
    give(&alloc, small, layout(BYTE_TIER));
    assert_eq!(source.live_pages(), REGION_PAGES);
}

/// A machine too short for a region still serves the request the region was to
/// hold, for as long as it has a page.
#[test]
fn a_small_request_is_served_from_the_last_page() {
    let alloc = fixture(64);
    let source = mock_source!(REGION_PAGES + 1);
    alloc.install_source(source);
    let rest = layout(REGION_PAGES * PAGE_SIZE);
    let held = take(&alloc, rest);
    let small = take(&alloc, layout(BYTE_TIER));
    assert_eq!(source.live_pages(), REGION_PAGES + 1);
    give(&alloc, small, layout(BYTE_TIER));
    give(&alloc, held, rest);
    assert_eq!((alloc.used(), source.live_pages()), (0, 1));
}

#[test]
fn a_kept_region_in_use_again_is_not_given_back() {
    let alloc = fixture(64);
    let source = mock_source!(REGION_PAGES);
    alloc.install_source(source);
    let small = layout(BYTE_TIER);
    let first = take(&alloc, small);
    give(&alloc, first, small);
    let again = take(&alloc, small);
    // SAFETY: non-zero layout.
    let refused = unsafe { alloc.alloc(layout(2 * PAGE_SIZE)) };
    assert!(
        refused.is_null(),
        "the source has nothing, and neither has the heap"
    );
    // SAFETY: still live: the refusal took nothing from under it.
    assert!((0..BYTE_TIER).all(|at| unsafe { again.add(at).read() } == 0xA5));
    give(&alloc, again, small);
}

/// The reported figure is what the System Information API serves as the kernel
/// heap size, so it must be the live total and not the bootstrap constant the
/// allocator was built over.
#[test]
fn capacity_tracks_the_bootstrap_and_everything_drawn() {
    let alloc = fixture(64);
    let source = mock_source!();
    alloc.install_source(source);
    assert_eq!(alloc.capacity(), 0, "nothing is planted before first use");

    let run = take(&alloc, layout(3 * PAGE_SIZE));
    assert_eq!(alloc.capacity(), 64 + 3 * PAGE_SIZE);
    let small = take(&alloc, layout(BYTE_TIER));
    let grown = alloc.capacity();
    assert!(grown > 64 + (3 + REGION_PAGES - 1) * PAGE_SIZE);
    assert!(grown <= 64 + source.live_pages() * PAGE_SIZE);
    give(&alloc, run, layout(3 * PAGE_SIZE));
    assert_eq!(alloc.capacity(), grown - 3 * PAGE_SIZE);
    give(&alloc, small, layout(BYTE_TIER));
}

#[test]
fn deterministic_oom_when_the_source_is_exhausted() {
    // A source with nothing makes `alloc` fail closed with null (never a
    // panic), whichever tier the request is, unless the bootstrap holds it.
    let alloc = fixture(1 << 15);
    let source = mock_source!(0);
    alloc.install_source(source);
    // SAFETY: non-zero layout.
    assert!(unsafe { alloc.alloc(layout(1 << 16)) }.is_null());
    for size in [16, BYTE_TIER, PAGE_SIZE, 3 * PAGE_SIZE] {
        let ptr = take(&alloc, layout(size));
        give(&alloc, ptr, layout(size));
    }
}

/// Every tier serves before a source is installed, and what it served goes
/// back where it came from afterwards.
#[test]
fn a_run_served_before_the_source_goes_back_to_the_bootstrap() {
    let alloc = fixture(1 << 16);
    let run = layout(5 * PAGE_SIZE);
    let early = take(&alloc, run);
    let source = mock_source!();
    alloc.install_source(source);
    let late = take(&alloc, run);
    assert!(!source.issued(early) && source.issued(late));
    // The mock refuses a run it never issued.
    give(&alloc, early, run);
    give(&alloc, late, run);
    assert_eq!((source.live_pages(), alloc.used()), (0, 0));
}

/// The bootstrap region gives up the whole pages its last block does not need
/// and is a region still: what it holds stands, what is freed joins it again,
/// and nothing is ever handed out of what went.
#[test]
fn the_unused_end_of_the_bootstrap_is_given_up_for_good() {
    let alloc = fixture(16 * PAGE_SIZE);
    let small = layout(BYTE_TIER);
    let kept = take(&alloc, small);
    let before = alloc.capacity();
    let given = alloc.surrender_tail(0).expect("most of it is unused");
    assert_eq!(given, PAGE_SIZE..16 * PAGE_SIZE, "all but the page in use");
    assert_eq!(alloc.capacity(), before - given.len());
    // SAFETY: within the arena, and the heap gave these pages up.
    let tail = unsafe { alloc.base().add(given.start) };
    // SAFETY: as above.
    unsafe { tail.write_bytes(0x5A, given.len()) };
    assert_eq!(alloc.surrender_tail(0), None, "nothing is left to give");

    let mut served = std::vec::Vec::new();
    loop {
        // SAFETY: non-zero layout.
        let ptr = unsafe { alloc.alloc(small) };
        if ptr.is_null() {
            break;
        }
        assert!(ptr.addr() + BYTE_TIER <= tail.addr());
        served.push(ptr);
    }
    assert!(!served.is_empty(), "the rest of the page still serves");
    for ptr in served {
        give(&alloc, ptr, small);
    }
    // SAFETY: `kept` is live, and the surrendered pages are this test's.
    unsafe {
        assert!((0..BYTE_TIER).all(|at| kept.add(at).read() == 0xA5));
        assert!((0..given.len()).all(|at| tail.add(at).read() == 0x5A));
    }
    give(&alloc, kept, small);
    assert_eq!(alloc.used(), 0);
}

/// A region whose end is in use, or has less than a page free there, gives up
/// nothing.
#[test]
fn a_bootstrap_in_use_to_its_end_gives_up_nothing() {
    let alloc = fixture(4 * PAGE_SIZE);
    let most = layout(3 * PAGE_SIZE + PAGE_SIZE / 2);
    let held = take(&alloc, most);
    assert_eq!(alloc.surrender_tail(0), None, "less than a page is free");
    give(&alloc, held, most);
    let whole = layout(4 * PAGE_SIZE - HEADER);
    let held = take(&alloc, whole);
    assert_eq!(alloc.surrender_tail(0), None, "none is free");
    give(&alloc, held, whole);
    assert_eq!(
        alloc.surrender_tail(4 * PAGE_SIZE),
        None,
        "all of it is kept"
    );
    assert_eq!(alloc.surrender_tail(usize::MAX), None);
    let given = alloc.surrender_tail(PAGE_SIZE + 1);
    assert_eq!(
        given,
        Some(2 * PAGE_SIZE..4 * PAGE_SIZE),
        "but what is kept"
    );
    let given = alloc.surrender_tail(0);
    assert_eq!(
        given,
        Some(PAGE_SIZE..2 * PAGE_SIZE),
        "its first page stays"
    );
}

/// Pages the bootstrap gave up and the source hands out again are the
/// source's: freed, they never go back to the heap that once held them.
#[test]
fn surrendered_pages_handed_out_again_belong_to_the_source() {
    /// Hands out exactly the pages the bootstrap region gave up.
    struct Reissued {
        run: std::sync::Mutex<Option<(NonNull<u8>, usize)>>,
        back: std::sync::Mutex<usize>,
    }
    // SAFETY: the pointer is only ever handed out or compared, under the lock.
    unsafe impl Sync for Reissued {}
    impl HeapSource for Reissued {
        fn alloc_pages(&self, pages: usize) -> Option<NonNull<u8>> {
            let mut run = self.run.lock().unwrap();
            run.take_if(|&mut (_, held)| held == pages)
                .map(|(base, _)| base)
        }

        fn free_pages(&self, base: NonNull<u8>, pages: usize) {
            *self.back.lock().unwrap() += pages;
            *self.run.lock().unwrap() = Some((base, pages));
        }
    }
    static SOURCE: Reissued = Reissued {
        run: std::sync::Mutex::new(None),
        back: std::sync::Mutex::new(0),
    };
    let alloc = fixture(8 * PAGE_SIZE);
    let given = alloc.surrender_tail(0).expect("unused");
    let pages = given.len() / PAGE_SIZE;
    // SAFETY: within the arena, and the heap gave these pages up.
    let base = NonNull::new(unsafe { alloc.base().add(given.start) }).expect("an address");
    *SOURCE.run.lock().unwrap() = Some((base, pages));
    alloc.install_source(&SOURCE);
    let run = layout(pages * PAGE_SIZE);
    let ptr = take(&alloc, run);
    assert_eq!(ptr, base.as_ptr(), "the very pages it gave up");
    give(&alloc, ptr, run);
    assert_eq!(*SOURCE.back.lock().unwrap(), pages);
}

#[test]
fn a_grown_region_does_not_coalesce_into_the_bootstrap() {
    // The boundary guard keeps a grown region distinct from the bootstrap,
    // and one grown region from the next, so a drained one is recognised as
    // whole and returned however its neighbours stand.
    let alloc = fixture(PAGE_SIZE);
    let source = mock_source!();
    alloc.install_source(source);
    let small = layout(BYTE_TIER);
    let live: std::vec::Vec<_> = (0..3 * REGION_PAGES * PAGE_SIZE / BYTE_TIER)
        .map(|_| take(&alloc, small))
        .collect();
    let regions = source.live_pages() / REGION_PAGES;
    assert!(regions >= 3);
    let (keep, rest) = live.split_first().expect("some");
    assert!(!source.issued(*keep), "the bootstrap serves first");
    for &ptr in rest {
        give(&alloc, ptr, small);
    }
    assert_eq!(source.live_pages(), REGION_PAGES, "all but the kept one");
    give(&alloc, *keep, small);
    assert_eq!(alloc.used(), 0);
}

extern crate alloc;

/// The regression gate for the scaling cliff this allocator was rewritten to
/// remove: allocate and free at a *constant* cost however far the heap has
/// grown.
///
/// The predecessor walked an address-sorted hole list on both `alloc` and
/// `dealloc` and the whole region list on every `dealloc`, and a region
/// separator kept the hole count at or above the region count — so per-operation
/// cost rose linearly with how much the heap had ever grown, taxing every
/// allocation in the kernel. Wall-clock is load-dependent and never a gate, so
/// the assertion is on the *number of other nodes reached*, which is what a
/// reintroduced walk would inflate.
#[test]
fn per_operation_node_reach_does_not_grow_with_the_heap() {
    // A handful of neighbour touches, whatever the heap size: a segregated
    // list is entered by bit-scan and coalescing reaches one block each way.
    const BOUND: usize = 8;
    const ROUNDS: usize = MOCK_ARENA / PAGE_SIZE * 6;
    let alloc = fixture(4096);
    let source = mock_source!();
    alloc.install_source(source);

    let layout = Layout::from_size_align(BYTE_TIER, 8).unwrap();
    let mut live = std::vec::Vec::new();
    let mut worst_when_small = 0usize;
    let mut worst_when_large = 0usize;

    // Grow the heap well past its bootstrap arena, sampling the per-operation
    // reach early (few regions) and late (many regions).
    for round in 0..ROUNDS {
        let _ = alloc.take_steps();
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(layout) };
        assert!(!p.is_null());
        let alloc_steps = alloc.take_steps();
        live.push(p);

        // Free an older block so both paths are exercised against a heap that
        // holds many regions at once, a hole in each.
        let free_steps = if round % 8 == 7 {
            let old = live.remove(round / 8);
            // SAFETY: `old` came from this allocator with `layout`.
            unsafe { alloc.dealloc(old, layout) };
            alloc.take_steps()
        } else {
            0
        };
        let worst = alloc_steps.max(free_steps);
        if round < 16 {
            worst_when_small = worst_when_small.max(worst);
        } else if round >= ROUNDS / 2 {
            worst_when_large = worst_when_large.max(worst);
        }
    }
    assert!(source.live_pages() > 8 * REGION_PAGES, "many regions");
    for p in live {
        // SAFETY: each pointer came from this allocator with `layout`.
        unsafe { alloc.dealloc(p, layout) };
    }

    assert!(
        worst_when_large <= BOUND,
        "per-operation node reach must stay constant as the heap grows: \
         {worst_when_large} nodes reached with a large heap (bound {BOUND})"
    );
    assert!(
        worst_when_large <= worst_when_small.max(BOUND),
        "per-operation node reach grew with the heap: {worst_when_small} \
         nodes when small, {worst_when_large} when large"
    );
}

// --- Slab-tier tests ----------------------------------------------------

/// Every slab class, smallest first.
fn slab_classes() -> impl Iterator<Item = usize> {
    0..SLAB_CLASSES
}

#[test]
fn routing_is_a_pure_function_of_the_layout() {
    // Whatever a layout routes to, it routes there every time, and a class the
    // slab claims is wide enough for both the size and the alignment. No run
    // is ever a class's.
    for size in [
        1usize,
        8,
        MIN_CLASS,
        MIN_CLASS + 1,
        1000,
        PAGE_SIZE - 1,
        PAGE_SIZE,
    ] {
        for align in [1usize, 8, 64, 512, PAGE_SIZE] {
            let layout = Layout::from_size_align(size, align).unwrap();
            let routed = slab_class(layout);
            assert_eq!(
                routed,
                slab_class(layout),
                "routing must not depend on anything but the layout"
            );
            assert!(!is_run(layout));
            let Some(class) = routed else {
                continue;
            };
            let width = class_size(class);
            assert!(width >= size, "class {width} must hold {size} bytes");
            assert!(width >= align, "class {width} must satisfy align {align}");
            assert!(width.is_power_of_two() && width <= PAGE_SIZE);
        }
    }
    // A page-sized request is always the slab's — that is what the granule
    // class exists for.
    assert_eq!(
        slab_class(Layout::from_size_align(PAGE_SIZE, 8).unwrap()),
        Some(SLAB_CLASSES - 1)
    );
    // Past the granule in size it is pages of its own, and past it in
    // alignment the byte-granular tier's, whatever its size.
    for (size, align, run) in [
        (PAGE_SIZE + 1, 8, true),
        (9 * PAGE_SIZE, PAGE_SIZE, true),
        (8, 2 * PAGE_SIZE, false),
        (9 * PAGE_SIZE, 2 * PAGE_SIZE, false),
    ] {
        let layout = Layout::from_size_align(size, align).unwrap();
        assert_eq!((slab_class(layout), is_run(layout)), (None, run));
    }
}

#[test]
fn the_slab_never_costs_more_per_object_than_the_byte_tier() {
    // The ceiling on sub-granule classes is derived from exactly this
    // comparison, so a change to either side of it must keep the property: no
    // class the slab claims may cost more per object than a byte-tier block of
    // the same width would.
    for class in slab_classes() {
        let width = class_size(class);
        let cost = if width == PAGE_SIZE {
            // No descriptor: the page is the object.
            PAGE_SIZE
        } else {
            PAGE_SIZE / objects_per_page(width)
        };
        let block = super::block_size(width).expect("a class fits a block");
        assert!(
            cost <= block,
            "class {width} costs {cost} bytes per object where the byte tier \
             would charge {block}"
        );
    }
    // And the first width above the ceiling is one the byte tier serves.
    let over = class_size(SLAB_CLASSES - 2) * 2;
    if over < PAGE_SIZE {
        assert_eq!(
            slab_class(Layout::from_size_align(over, 8).unwrap()),
            None,
            "width {over} costs more as a slab, so the byte tier must take it"
        );
    }
}

#[test]
fn every_class_round_trips_and_hands_the_object_back() {
    let alloc = fixture(1 << 17);
    for class in slab_classes() {
        let size = class_size(class);
        let layout = Layout::from_size_align(size, 8).unwrap();
        // SAFETY: non-zero layout.
        let a = unsafe { alloc.alloc(layout) };
        assert!(!a.is_null(), "class {size} must be served");
        assert_eq!(a.addr() % size, 0, "class {size} object is size-aligned");
        // The whole object is writable and disjoint from the descriptor.
        // SAFETY: `a` owns `size` writable bytes per the alloc contract.
        unsafe { core::ptr::write_bytes(a, 0x5A, size) };
        // SAFETY: `a` came from this allocator with `layout`.
        unsafe { alloc.dealloc(a, layout) };
        // SAFETY: non-zero layout.
        let b = unsafe { alloc.alloc(layout) };
        assert_eq!(a, b, "class {size}: a freed object must be reusable");
        // SAFETY: `b` came from this allocator with `layout`.
        unsafe { alloc.dealloc(b, layout) };
    }
}

#[test]
fn a_page_full_of_objects_is_disjoint_and_never_overlaps_the_descriptor() {
    let alloc = fixture(1 << 17);
    // A middling class, so a page holds several objects.
    let size = MIN_CLASS * 4;
    let layout = Layout::from_size_align(size, 8).unwrap();
    let per_page = objects_per_page(size);

    let mut live = std::vec::Vec::new();
    for _ in 0..per_page {
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(layout) };
        assert!(!p.is_null());
        // SAFETY: `p` owns `size` writable bytes.
        unsafe { core::ptr::write_bytes(p, 0xC3, size) };
        live.push(p);
    }
    let page = live[0].addr() & !(PAGE_SIZE - 1);
    assert!(
        live.iter().all(|p| p.addr() & !(PAGE_SIZE - 1) == page),
        "one page serves its whole object count before another is drawn"
    );
    assert!(
        live.iter().all(|p| p.addr() >= page + size),
        "no object may overlap the page's own descriptor slot"
    );
    live.sort_unstable();
    live.dedup();
    assert_eq!(live.len(), per_page, "objects must be disjoint");

    for p in live {
        // SAFETY: each came from this allocator with `layout`.
        unsafe { alloc.dealloc(p, layout) };
    }
}

#[test]
fn a_page_sized_allocation_takes_exactly_one_page_and_no_header() {
    let alloc = fixture(1 << 16);
    let source = mock_source!();
    alloc.install_source(source);

    // One byte-tier round trip first, so the bootstrap region is accounted and
    // the reading below moves only if the page draw moves it.
    let warm = Layout::from_size_align(BYTE_TIER, 8).unwrap();
    // SAFETY: non-zero layout.
    let w = unsafe { alloc.alloc(warm) };
    assert!(!w.is_null());
    // SAFETY: `w` came from this allocator with `warm`.
    unsafe { alloc.dealloc(w, warm) };

    let layout = Layout::from_size_align(PAGE_SIZE, 8).unwrap();
    let before = alloc.remaining();
    // SAFETY: non-zero layout.
    let p = unsafe { alloc.alloc(layout) };
    assert!(!p.is_null(), "a page-sized request must be served");
    assert_eq!(
        source.live_pages(),
        1,
        "a page-sized allocation must cost exactly one page"
    );
    assert_eq!(
        p.addr() % PAGE_SIZE,
        0,
        "the object starts at the page base, so it carries no header"
    );
    assert_eq!(
        alloc.remaining(),
        before,
        "a page from the supply was never part of the byte tier's free space"
    );
    // SAFETY: `p` owns a whole page per the alloc contract; writing it all
    // proves nothing else shares the page.
    unsafe { core::ptr::write_bytes(p, 0xA5, PAGE_SIZE) };
    // SAFETY: `p` came from this allocator with `layout`.
    unsafe { alloc.dealloc(p, layout) };
}

#[test]
fn a_drained_page_goes_back_and_exactly_one_is_kept() {
    let alloc = fixture(64);
    let source = mock_source!();
    alloc.install_source(source);

    let layout = Layout::from_size_align(PAGE_SIZE, 8).unwrap();
    // SAFETY: non-zero layout.
    let a = unsafe { alloc.alloc(layout) };
    // SAFETY: non-zero layout.
    let b = unsafe { alloc.alloc(layout) };
    // SAFETY: non-zero layout.
    let c = unsafe { alloc.alloc(layout) };
    assert!(!a.is_null() && !b.is_null() && !c.is_null());
    assert_eq!(source.live_pages(), 3);

    // SAFETY: each came from this allocator with `layout`.
    unsafe {
        alloc.dealloc(a, layout);
        alloc.dealloc(b, layout);
        alloc.dealloc(c, layout);
    }
    assert_eq!(
        source.live_pages(),
        1,
        "an idle class keeps one page and returns the rest"
    );

    // The kept page is handed straight back out rather than drawn again.
    let draws = source.draws();
    // SAFETY: non-zero layout.
    let d = unsafe { alloc.alloc(layout) };
    assert!(!d.is_null());
    assert_eq!(
        source.draws(),
        draws,
        "the retained page must serve the next allocation"
    );
    // SAFETY: `d` came from this allocator with `layout`.
    unsafe { alloc.dealloc(d, layout) };
}

#[test]
fn routing_and_provenance_survive_the_source_install() {
    // The trap this forecloses: an object allocated before the source exists
    // must be freed exactly the way it was allocated. Its page came from the
    // bootstrap region, so it goes back there — never to the source, which
    // never issued it.
    let alloc = fixture(1 << 17);

    let mut live = std::vec::Vec::new();
    for class in slab_classes() {
        let layout = Layout::from_size_align(class_size(class), 8).unwrap();
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(layout) };
        assert!(
            !p.is_null(),
            "class {} served before the install",
            class_size(class)
        );
        live.push((p, layout));
    }

    let source = mock_source!();
    alloc.install_source(source);

    for (p, layout) in live.drain(..) {
        // SAFETY: each came from this allocator with its layout.
        unsafe { alloc.dealloc(p, layout) };
    }
    assert_eq!(
        source.draws(),
        0,
        "the source issued no page, so none may be returned to it"
    );

    // Each class kept one bootstrap page back, so the next allocation reuses
    // that and only the one after it has to draw — and that one comes from
    // the source. Freeing both then returns each page to its own supply.
    let layout = Layout::from_size_align(PAGE_SIZE, 8).unwrap();
    // SAFETY: non-zero layout.
    let kept = unsafe { alloc.alloc(layout) };
    // SAFETY: non-zero layout.
    let drawn = unsafe { alloc.alloc(layout) };
    assert!(!kept.is_null() && !drawn.is_null());
    assert!(
        !source.issued(kept),
        "the page kept back before the install serves first"
    );
    assert!(
        source.issued(drawn),
        "a page drawn after the install comes from the source"
    );
    // SAFETY: each came from this allocator with `layout`.
    unsafe {
        alloc.dealloc(kept, layout);
        alloc.dealloc(drawn, layout);
    }
    assert_eq!(
        source.live_pages(),
        0,
        "the source's page went back to the source, not to the bootstrap"
    );
}

#[test]
fn pages_the_source_cannot_supply_are_never_carved_from_a_grown_region() {
    // Provenance is recovered by a range test against the bootstrap region,
    // so pages carved out of a *grown* region could not be told from pages the
    // source issued. The heap refuses them and fails closed instead, though
    // the region has room.
    let alloc = fixture(64);
    let source = mock_source!(REGION_PAGES);
    alloc.install_source(source);
    let small = take(&alloc, layout(BYTE_TIER));
    assert!(alloc.remaining() > 8 * PAGE_SIZE, "the region has the room");
    for size in [64, PAGE_SIZE, 4 * PAGE_SIZE] {
        // SAFETY: non-zero layout.
        let refused = unsafe { alloc.alloc(layout(size)) };
        assert!(refused.is_null(), "{size} bytes");
    }
    give(&alloc, small, layout(BYTE_TIER));
}

#[test]
fn the_source_is_set_once() {
    let alloc = fixture(64);
    let first = mock_source!();
    let second = mock_source!();
    alloc.install_source(first);
    alloc.install_source(second);

    let layout = Layout::from_size_align(PAGE_SIZE, 8).unwrap();
    // SAFETY: non-zero layout.
    let p = unsafe { alloc.alloc(layout) };
    assert!(!p.is_null());
    assert_eq!(first.live_pages(), 1, "the first source still supplies");
    assert_eq!(
        second.draws(),
        0,
        "a later install must not take over memory the first one issued"
    );
    // SAFETY: `p` came from this allocator with `layout`.
    unsafe { alloc.dealloc(p, layout) };
}

#[test]
fn retained_pages_are_reclaimed_before_an_allocation_is_refused() {
    let alloc = fixture(1 << 16);

    // Touch a small class so it retains a page, then release it.
    let small = Layout::from_size_align(64, 8).unwrap();
    // SAFETY: non-zero layout.
    let p = unsafe { alloc.alloc(small) };
    assert!(!p.is_null());
    // SAFETY: `p` came from this allocator with `small`.
    unsafe { alloc.dealloc(p, small) };
    assert!(
        alloc.used() > 0,
        "the drained page is kept back, so the heap still holds it"
    );

    // A byte-tier request that only fits if the retained page comes back.
    let whole = Layout::from_size_align((1 << 16) - MIN_BLOCK, 8).unwrap();
    // SAFETY: non-zero layout.
    let big = unsafe { alloc.alloc(whole) };
    assert!(
        !big.is_null(),
        "the heap must reclaim its retained pages before refusing"
    );
    // SAFETY: `big` came from this allocator with `whole`.
    unsafe { alloc.dealloc(big, whole) };
    assert_eq!(alloc.used(), 0);
}

#[test]
fn slab_per_operation_node_reach_stays_constant_as_pages_accumulate() {
    // The slab's own version of the O(1) gate: a page that fills or drains is
    // unlinked through its own two links, never found by walking the class's
    // page list.
    const BOUND: usize = 4;
    let alloc = fixture(1 << 17);
    let source = mock_source!();
    alloc.install_source(source);

    let size = MIN_CLASS * 2;
    let layout = Layout::from_size_align(size, 8).unwrap();
    let per_page = objects_per_page(size);

    let mut live = std::vec::Vec::new();
    let mut worst_when_small = 0usize;
    let mut worst_when_large = 0usize;
    // Enough objects to fill many pages, so the partial list is long.
    for round in 0..(per_page * 40) {
        let _ = alloc.take_steps();
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(layout) };
        assert!(!p.is_null());
        let alloc_steps = alloc.take_steps();
        live.push(p);

        // Free an older object so both paths run against a long list.
        let free_steps = if live.len() > per_page * 2 {
            let old = live.remove(0);
            // SAFETY: `old` came from this allocator with `layout`.
            unsafe { alloc.dealloc(old, layout) };
            alloc.take_steps()
        } else {
            0
        };
        let worst = alloc_steps.max(free_steps);
        if round < per_page {
            worst_when_small = worst_when_small.max(worst);
        } else if round >= per_page * 20 {
            worst_when_large = worst_when_large.max(worst);
        }
    }
    for p in live {
        // SAFETY: each came from this allocator with `layout`.
        unsafe { alloc.dealloc(p, layout) };
    }
    assert!(
        worst_when_large <= BOUND,
        "slab per-operation node reach must stay constant: {worst_when_large} \
         nodes reached with many pages live (bound {BOUND})"
    );
    assert!(
        worst_when_large <= worst_when_small.max(BOUND),
        "slab per-operation node reach grew with the page count: \
         {worst_when_small} when few, {worst_when_large} when many"
    );
}

#[test]
fn freeing_from_a_filled_page_puts_it_back_on_the_partial_list() {
    let alloc = fixture(1 << 17);
    let source = mock_source!();
    alloc.install_source(source);

    let size = MIN_CLASS * 2;
    let layout = Layout::from_size_align(size, 8).unwrap();
    let per_page = objects_per_page(size);

    // Fill two whole pages.
    let mut live = std::vec::Vec::new();
    for _ in 0..(per_page * 2) {
        // SAFETY: non-zero layout.
        let p = unsafe { alloc.alloc(layout) };
        assert!(!p.is_null());
        live.push(p);
    }
    assert_eq!(source.live_pages(), 2, "two full pages, no more");

    // Free one object out of the *first* page, which is full and so on no
    // list; the next allocation must reuse it rather than draw a third page.
    let freed = live[0];
    // SAFETY: `freed` came from this allocator with `layout`.
    unsafe { alloc.dealloc(freed, layout) };
    // SAFETY: non-zero layout.
    let again = unsafe { alloc.alloc(layout) };
    assert_eq!(again, freed, "the refilled page must serve the next object");
    assert_eq!(source.live_pages(), 2, "no extra page was drawn");
    live[0] = again;

    for p in live {
        // SAFETY: each came from this allocator with `layout`.
        unsafe { alloc.dealloc(p, layout) };
    }
    assert_eq!(source.live_pages(), 1, "one page kept, the rest returned");
}

/// An `Arena` backs an allocator as a plain `static`: its arena pointer is its
/// own first byte, page-aligned, and the memory served from it is writable —
/// so no binary needs a `static mut` for its heap.
#[test]
fn a_plain_static_heap_backs_an_allocator() {
    static HEAP: Arena<HEAP_BYTES> = Arena::ZERO;
    let base = HEAP.as_mut_ptr();
    assert_eq!(base, core::ptr::addr_of!(HEAP).cast::<u8>().cast_mut());
    assert_eq!(base.addr() % PAGE_SIZE, 0);
    // SAFETY: the static outlives the allocator, and nothing else in the test
    // binary touches it.
    let alloc = unsafe { FreeListAllocator::new(base, HEAP_BYTES) };
    let layout = Layout::from_size_align(64, 16).unwrap();
    // SAFETY: a non-zero layout on a fresh allocator.
    let block = unsafe { alloc.alloc(layout) };
    assert!(!block.is_null());
    // SAFETY: `block` is a live 64-byte allocation from `alloc`, freed once.
    unsafe {
        block.write_bytes(0xa5, 64);
        assert_eq!(*block.add(63), 0xa5);
        alloc.dealloc(block, layout);
    }
}
