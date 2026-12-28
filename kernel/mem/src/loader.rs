//! Mapping the pages of a validated `rxe` load image into an [`AddressSpace`].
//!
//! The load-time policy — W^X segments, mandatory PIE, the CFI
//! type-tag, and the KASLR bias — is enforced by `tairix_abi::rxe` when a
//! [`LoadImage`](tairix_abi::rxe::LoadImage) is parsed. This module holds the
//! page permissions a segment's [`RxePermission`] dictates and the one loop that
//! maps a region's pages; [`crate::spawn`] drives it over a whole image, filling
//! each page.
//!
//! W^X holds twice over: a writable-and-executable [`MapFlags`] is never
//! constructed (a [`RxePermission`] cannot be both), and the
//! underlying [`PageTable`] backend independently rejects any such
//! combination. Frame allocation is injected as a closure so
//! this module stays free of any particular allocator and is fully
//! host-testable.

use tairix_abi::rxe::{RxeError, RxePermission, RXE_PAGE_SIZE};

use crate::frame::{Frame, PAGE_SIZE};
use crate::vmm::{AddressSpace, MapFlags, Page, PageTable, PageTableError, VirtAddr};
use crate::zeroed::Pooled;

/// The `rxe` page size must match the kernel frame size; the per-page
/// mapping loop below relies on the two being identical.
const _: () = assert!(RXE_PAGE_SIZE == PAGE_SIZE as u64);

/// Why mapping an `rxe` load image failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LoadError {
    /// A relocated address computation overflowed the address space.
    Layout(RxeError),
    /// The page table refused a mapping (e.g. an address already mapped).
    PageTable(PageTableError),
    /// The page table refused to map `frame`, drawn for the page and so in
    /// no space: the drawer's to give back.
    Refused {
        /// The frame drawn for the page.
        frame: Frame,
        /// Why the table refused it.
        cause: PageTableError,
    },
    /// The injected frame allocator ran out of frames.
    OutOfFrames,
}

impl LoadError {
    /// The frame a refused mapping leaves its drawer to give back.
    #[must_use]
    pub const fn unmapped_frame(&self) -> Option<Frame> {
        match self {
            Self::Refused { frame, .. } => Some(*frame),
            _ => None,
        }
    }
}

impl From<RxeError> for LoadError {
    fn from(e: RxeError) -> Self {
        Self::Layout(e)
    }
}

impl From<PageTableError> for LoadError {
    fn from(e: PageTableError) -> Self {
        Self::PageTable(e)
    }
}

/// The [`MapFlags`] a segment with permission `perm` is mapped with.
///
/// Always user-accessible and readable; execute and write are added per
/// the permission. The write-and-execute combination is unrepresentable
/// because [`RxePermission`] cannot be both (the W^X invariant).
#[must_use]
pub fn map_flags_for(perm: RxePermission) -> MapFlags {
    let base = MapFlags::READ | MapFlags::USER;
    match perm {
        RxePermission::ReadOnly => base,
        RxePermission::ReadExecute => base | MapFlags::EXEC,
        RxePermission::ReadWrite => base | MapFlags::WRITE,
    }
}

/// Map `page_count` consecutive pages starting at `base_va`, allocating one
/// frame per page through `alloc_frame` and mapping it with `flags`, invoking
/// `per_page(page_index, frame)` immediately after each page is mapped.
///
/// The frame may hold what its last holder left, so `per_page` writes it whole
/// — segment content, a zeroed stack, or the startup-vector block — before the
/// process it is mapped for ever runs.
///
/// The error type `E` is generic so callers can thread their own richer
/// error (e.g. [`crate::spawn::SpawnError`]) through the `per_page` hook while
/// the mapping failures surface as [`LoadError`] converted via `E::from`.
///
/// # Errors
///
/// * [`LoadError::Layout`] (converted into `E`) if a page address overflows.
/// * [`LoadError::OutOfFrames`] (converted into `E`) if `alloc_frame` is
///   exhausted.
/// * [`LoadError::Refused`] (converted into `E`) if the table refuses a
///   mapping, handing back the frame drawn for it.
/// * any error `per_page` returns.
pub(crate) fn map_region<P, A, F, E>(
    space: &mut AddressSpace<P>,
    base_va: u64,
    page_count: u64,
    flags: MapFlags,
    alloc_frame: &mut A,
    mut per_page: F,
) -> Result<(), E>
where
    P: PageTable,
    A: FnMut() -> Option<Pooled<Frame>>,
    F: FnMut(u64, Pooled<Frame>) -> Result<(), E>,
    E: From<LoadError>,
{
    for page_index in 0..page_count {
        let page_offset = page_index
            .checked_mul(RXE_PAGE_SIZE)
            .ok_or(LoadError::Layout(RxeError::AddressOverflow))
            .map_err(E::from)?;
        let vaddr = base_va
            .checked_add(page_offset)
            .ok_or(LoadError::Layout(RxeError::AddressOverflow))
            .map_err(E::from)?;
        let page = Page::from_addr(VirtAddr::new(vaddr))
            .map_err(LoadError::from)
            .map_err(E::from)?;
        let frame = alloc_frame()
            .ok_or(LoadError::OutOfFrames)
            .map_err(E::from)?;
        if let Err(cause) = space.map(page, *frame, flags) {
            let frame = frame.into_inner();
            return Err(E::from(LoadError::Refused { frame, cause }));
        }
        per_page(page_index, frame)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{map_flags_for, map_region, LoadError};
    use crate::frame::Frame;
    use crate::vmm::PageTableError;
    use crate::vmm::{AddressSpace, HostPageTable, MapFlags, Page, VirtAddr};
    use crate::zeroed::Pooled;
    use tairix_abi::rxe::RxePermission;

    const CODE: MapFlags = MapFlags::READ.union(MapFlags::EXEC).union(MapFlags::USER);

    fn frame_source() -> impl FnMut() -> Option<Pooled<Frame>> {
        let mut next = 0usize;
        move || {
            next += 1;
            Some(Frame(next).into())
        }
    }

    fn page(addr: u64) -> Page {
        Page::from_addr(VirtAddr::new(addr)).expect("aligned")
    }

    /// Each page is mapped as asked, in order, and handed over with its frame.
    #[test]
    fn every_page_of_a_region_is_mapped_and_handed_over() {
        let mut space = AddressSpace::new(HostPageTable::new());
        let mut handed = alloc::vec::Vec::new();
        map_region(
            &mut space,
            0x1000,
            3,
            CODE,
            &mut frame_source(),
            |index, frame| {
                handed.push((index, frame.into_inner()));
                Ok::<(), LoadError>(())
            },
        )
        .expect("mapped");
        assert_eq!(handed, [(0, Frame(1)), (1, Frame(2)), (2, Frame(3))]);
        assert_eq!(space.mapped_pages(), 3);
        for (index, frame) in handed {
            let mapped = space.translate(page(0x1000 + index * 0x1000));
            assert_eq!(mapped, Some((frame, CODE)));
        }
    }

    #[test]
    fn reports_out_of_frames() {
        let mut space = AddressSpace::new(HostPageTable::new());
        let err = map_region(&mut space, 0x1000, 1, CODE, &mut || None, |_, _| {
            Ok::<(), LoadError>(())
        })
        .unwrap_err();
        assert_eq!(err, LoadError::OutOfFrames);
    }

    /// A page the table refuses hands back the frame drawn for it, which is
    /// in no space to be returned from.
    #[test]
    fn a_refused_mapping_hands_back_its_frame() {
        let mut space = AddressSpace::new(HostPageTable::new());
        space
            .map(page(0x2000), Frame(99), MapFlags::READ | MapFlags::USER)
            .unwrap();
        let err = map_region(&mut space, 0x1000, 2, CODE, &mut frame_source(), |_, _| {
            Ok::<(), LoadError>(())
        })
        .unwrap_err();
        assert_eq!(
            err,
            LoadError::Refused {
                frame: Frame(2),
                cause: PageTableError::AlreadyMapped,
            }
        );
        assert_eq!(err.unmapped_frame(), Some(Frame(2)));
    }

    #[test]
    fn map_flags_never_writable_and_executable() {
        for perm in [
            RxePermission::ReadOnly,
            RxePermission::ReadExecute,
            RxePermission::ReadWrite,
        ] {
            let flags = map_flags_for(perm);
            assert!(flags.contains(MapFlags::READ));
            assert!(flags.contains(MapFlags::USER));
            assert!(!(flags.contains(MapFlags::WRITE) && flags.contains(MapFlags::EXEC)));
        }
    }
}
