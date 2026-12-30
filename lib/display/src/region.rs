//! The map-once seam over the kernel's `shm_map` of a region another task
//! granted: how a window server reads the frames an application owns, and those
//! the display lent it.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use tairix_abi::driver::display::BufferId;
use tairix_abi::{Errno, ProcId};

/// A mapped shared region the holder reads frames from, on any of its threads.
pub trait FrameRegion: Send + Sync {
    /// The mapped bytes. The length is fixed at map time.
    fn bytes(&self) -> &[u8];

    /// Have [`bytes`](Self::bytes) read what a device wrote there: one that goes past
    /// the CPUs' caches, as a client's does that draws in a frame the display lent it.
    /// Nothing else is written so, and the default does nothing.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn settle(&self) -> Result<(), Errno> {
        Ok(())
    }
}

/// The map-once seam over the kernel's `shm_map` of a granted handle.
///
/// Dropping the returned region is the implementation's cue to unmap.
pub trait ShmMapper {
    /// The region type a successful map yields.
    type Region: FrameRegion + 'static;

    /// Map the region `grantor` delegated as `handle`, which must hold at
    /// least `len` bytes and span no more pages than `len` does.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — the handle names no grant `grantor`
    ///   delegated this task.
    /// * [`Errno::LengthOutOfRange`] — the region is smaller than `len`, or
    ///   spans more pages.
    fn map(&mut self, grantor: ProcId, handle: u64, len: usize) -> Result<Self::Region, Errno>;
}

/// One frame of a mapped region, held for as long as anything still reads it:
/// the region stays mapped until its last holder lets go.
pub struct SharedFrame {
    region: Arc<dyn FrameRegion>,
    start: usize,
    len: usize,
    memory: FrameMemory,
    /// Whether the CPUs read what its client's device drew, which they do once one of
    /// them has first asked for the bytes of a lent frame. Each holder that asks before
    /// it hears of another's settling settles it too, so none reads it unsettled.
    settled: AtomicBool,
}

impl Clone for SharedFrame {
    fn clone(&self) -> Self {
        Self {
            region: Arc::clone(&self.region),
            settled: AtomicBool::new(self.settled.load(Ordering::Acquire)),
            ..*self
        }
    }
}

/// Whose memory a frame lies in.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum FrameMemory {
    /// Its client's own.
    Client,
    /// The display's, lent to its client, whose device draws there past the CPUs'
    /// caches: and the buffer it is while the display may show it as it lies.
    Lent(Option<BufferId>),
    /// Its holder's own, a frame the display lent copied there.
    Copied,
}

/// A frame's bytes in its holder's own memory.
struct Copied(Vec<u8>);

impl FrameRegion for Copied {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl SharedFrame {
    /// The `len` bytes of `region` from `start`, memory of its client's.
    ///
    /// # Errors
    ///
    /// [`Errno::DeviceFault`] for a span the region does not hold.
    pub fn new(region: Arc<dyn FrameRegion>, start: usize, len: usize) -> Result<Self, Errno> {
        Self::of(region, (start, len), FrameMemory::Client)
    }

    /// The first `len` bytes of `region`, which is `buffer` of the display's own,
    /// lent to the client that drew in it and presents it now.
    ///
    /// # Errors
    ///
    /// As [`Self::new`].
    pub fn lent(region: Arc<dyn FrameRegion>, len: usize, buffer: BufferId) -> Result<Self, Errno> {
        Self::of(region, (0, len), FrameMemory::Lent(Some(buffer)))
    }

    fn of(
        region: Arc<dyn FrameRegion>,
        (start, len): (usize, usize),
        memory: FrameMemory,
    ) -> Result<Self, Errno> {
        let end = start.checked_add(len).ok_or(Errno::DeviceFault)?;
        if end > region.bytes().len() {
            return Err(Errno::DeviceFault);
        }
        Ok(Self {
            region,
            start,
            len,
            memory,
            settled: AtomicBool::new(false),
        })
    }

    /// The buffer of the display's it is, where the display may show it as it
    /// lies.
    #[must_use]
    pub const fn lies_in(&self) -> Option<BufferId> {
        match self.memory {
            FrameMemory::Lent(buffer) => buffer,
            FrameMemory::Client | FrameMemory::Copied => None,
        }
    }

    /// Whether it lies in memory the display lent its client.
    #[must_use]
    pub const fn is_lent(&self) -> bool {
        matches!(self.memory, FrameMemory::Lent(_))
    }

    /// Whether its pixels are opaque whatever alpha they carry: nobody checked
    /// that of a frame the display lent, so it is shown so wherever it is.
    #[must_use]
    pub const fn is_opaque(&self) -> bool {
        !matches!(self.memory, FrameMemory::Client)
    }

    /// The display may show it as it lies no more: the buffer it is has been taken
    /// back.
    pub const fn take_back(&mut self) {
        if let FrameMemory::Lent(buffer) = &mut self.memory {
            *buffer = None;
        }
    }

    /// Whether `other` is this very frame, wherever each may be shown from.
    #[must_use]
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.region, &other.region)
            && (self.start, self.len) == (other.start, other.len)
    }

    /// Its bytes copied into memory of the caller's, shown as this one is.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] where they cannot be held.
    pub fn copied(&self) -> Result<Self, Errno> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.len)
            .map_err(|_| Errno::OutOfMemory)?;
        bytes.extend_from_slice(self.bytes());
        let memory = if self.is_opaque() {
            FrameMemory::Copied
        } else {
            FrameMemory::Client
        };
        let span = (0, bytes.len());
        Self::of(Arc::new(Copied(bytes)), span, memory)
    }

    /// How many bytes it is.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether it is none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The frame's bytes: of a lent one, what its client's device had drawn as they were
    /// first asked for.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        if self.is_lent() && !self.settled.load(Ordering::Acquire) {
            // Refused, its reader has some of what the frame held before, which is its
            // client's own too.
            let _ = self.region.settle();
            self.settled.store(true, Ordering::Release);
        }
        // A region's length is fixed when it is mapped, so the span checked on
        // construction is always there.
        self.region
            .bytes()
            .get(self.start..self.start.saturating_add(self.len))
            .unwrap_or_default()
    }
}

impl core::fmt::Debug for SharedFrame {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SharedFrame")
            .field("start", &self.start)
            .field("len", &self.len)
            .field("memory", &self.memory)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicUsize, Ordering};

    use super::{FrameRegion, SharedFrame};
    use tairix_abi::driver::display::BufferId;
    use tairix_abi::Errno;

    struct Bytes(Vec<u8>);

    impl FrameRegion for Bytes {
        fn bytes(&self) -> &[u8] {
            &self.0
        }
    }

    fn region() -> Arc<dyn FrameRegion> {
        Arc::new(Bytes((0..16).collect()))
    }

    #[test]
    fn a_frame_is_its_span_of_the_region_and_keeps_the_region_alive() {
        let region = region();
        let frame = SharedFrame::new(Arc::clone(&region), 4, 8).expect("inside");
        assert_eq!(frame.bytes(), &[4, 5, 6, 7, 8, 9, 10, 11]);
        drop(region);
        assert_eq!(
            frame.bytes(),
            &[4, 5, 6, 7, 8, 9, 10, 11],
            "held by the frame alone"
        );
    }

    /// Memory a device drew in past the CPUs' caches, which show what they held before
    /// until it is settled.
    struct Bypassed {
        before: Vec<u8>,
        after: Vec<u8>,
        settled: AtomicUsize,
    }

    impl Bypassed {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                before: vec![0xEE; 16],
                after: (0..16).collect(),
                settled: AtomicUsize::new(0),
            })
        }

        fn settled(&self) -> usize {
            self.settled.load(Ordering::Relaxed)
        }
    }

    impl FrameRegion for Bypassed {
        fn bytes(&self) -> &[u8] {
            if self.settled() > 0 {
                &self.after
            } else {
                &self.before
            }
        }

        fn settle(&self) -> Result<(), Errno> {
            self.settled.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    /// A lent frame's as `memory` holds it.
    fn lent(memory: &Arc<Bypassed>, buffer: BufferId) -> SharedFrame {
        let region = Arc::clone(memory) as Arc<dyn FrameRegion>;
        SharedFrame::lent(region, 12, buffer).expect("inside")
    }

    /// A frame the display lent says which buffer it is until it is taken back, and is
    /// opaque whichever; one copied from it is opaque still, holds the same bytes, and
    /// keeps nothing of the display's.
    #[test]
    fn a_lent_frame_is_named_until_it_is_taken_back() {
        let buffer = BufferId::new(9).expect("an id");
        let memory = Bypassed::new();
        let mut frame = lent(&memory, buffer);
        assert_eq!(frame.lies_in(), Some(buffer));
        assert!(frame.is_lent() && frame.is_opaque());
        let before = frame.clone();
        frame.take_back();
        assert_eq!(frame.lies_in(), None);
        assert!(frame.is_lent() && frame.is_opaque());
        assert!(frame.is_same(&before));
        let copy = frame.copied().expect("room");
        assert!(!copy.is_same(&frame) && !copy.is_lent() && copy.is_opaque());
        assert_eq!(copy.bytes(), &memory.after[..12]);
        drop((frame, before));
        assert_eq!(Arc::strong_count(&memory), 1, "the copy holds none of it");
        let client = SharedFrame::new(region(), 4, 8).expect("inside");
        assert!(!client.is_lent() && !client.is_opaque() && client.lies_in().is_none());
        assert!(!client.copied().expect("room").is_opaque());
    }

    /// A lent frame costs nothing until a CPU reads it, reads then as its client's device
    /// left it, and is settled no more until it is presented again.
    #[test]
    fn a_lent_frame_is_settled_as_it_is_first_read() {
        let memory = Bypassed::new();
        let buffer = BufferId::new(9).expect("an id");
        let shown = lent(&memory, buffer);
        let early = shown.clone();
        assert_eq!((shown.len(), shown.is_empty()), (12, false));
        assert_eq!(memory.settled(), 0, "nothing was read");
        for _ in 0..2 {
            assert_eq!(shown.bytes(), &memory.after[..12]);
        }
        assert_eq!(shown.clone().bytes(), shown.bytes());
        assert_eq!(
            memory.settled(),
            1,
            "once, for every holder that hears of it"
        );
        assert_eq!(early.bytes(), shown.bytes());
        assert_eq!(memory.settled(), 2, "a holder that did not settles it too");
        assert_eq!(lent(&memory, buffer).bytes(), shown.bytes());
        assert_eq!(memory.settled(), 3, "its client drew in it since");
        let own = Bypassed::new();
        let region = Arc::clone(&own) as Arc<dyn FrameRegion>;
        let frame = SharedFrame::new(region, 0, 12).expect("inside");
        assert_eq!(frame.bytes(), &own.before[..12]);
        assert_eq!(own.settled(), 0, "a client's own is read as it lies");
    }

    #[test]
    fn a_span_past_the_region_is_refused() {
        for (start, len) in [(9, 8), (0, 17), (usize::MAX, 2)] {
            assert_eq!(
                SharedFrame::new(region(), start, len).err(),
                Some(Errno::DeviceFault),
                "{start} {len}"
            );
        }
    }
}
