//! A domain's flat table: one 32-bit entry per 4 KiB page of device address,
//! each naming its own page, a run aligned to 1 MiB or 64 KiB marked so the
//! TLB holds it whole.

use tairix_kernel_iommu_api::{Access, Block32, Entries32, IommuError, TableMemory, IO_PAGE_SIZE};

pub(crate) const SUPERPAGE: u32 = 1 << 31;
pub(crate) const BIGPAGE: u32 = 1 << 30;
pub(crate) const WRITABLE: u32 = 1 << 29;
pub(crate) const VALID: u32 = 1 << 28;
pub(crate) const FRAME: u32 = (1 << 24) - 1;

/// Entries a superpage and a big page span.
pub(crate) const SUPERPAGE_ENTRIES: usize = 256;
pub(crate) const BIGPAGE_ENTRIES: usize = 16;
/// Entries a MiB of device address takes, and the bytes they fill.
pub(crate) const ENTRIES_PER_MIB: usize = SUPERPAGE_ENTRIES;
pub(crate) const BYTES_PER_MIB: u64 = 1024;
const _: () = assert!(BYTES_PER_MIB == (ENTRIES_PER_MIB * 4) as u64);

/// The entries `[iova, iova + len)` covers under a cap of `cap_mib`.
fn span(iova: u64, len: u64, cap_mib: u32) -> Result<(usize, usize), IommuError> {
    if len == 0 || !iova.is_multiple_of(IO_PAGE_SIZE) || !len.is_multiple_of(IO_PAGE_SIZE) {
        return Err(IommuError::OutOfRange);
    }
    let first = usize::try_from(iova / IO_PAGE_SIZE).map_err(|_| IommuError::OutOfRange)?;
    let count = usize::try_from(len / IO_PAGE_SIZE).map_err(|_| IommuError::OutOfRange)?;
    let under_cap = usize::try_from(cap_mib)
        .map_err(|_| IommuError::OutOfRange)?
        .saturating_mul(ENTRIES_PER_MIB);
    match first.checked_add(count) {
        Some(end) if end <= under_cap => Ok((first, count)),
        _ => Err(IommuError::OutOfRange),
    }
}

/// The span and mark of the leaves at entry `at` of a run whose first device
/// page is `first` and first frame `frame`, with `left` entries to go.
fn run_at(first: usize, frame: usize, at: usize, left: usize) -> (usize, u32) {
    let aligned =
        |span: usize| (first + at).is_multiple_of(span) && (frame + at).is_multiple_of(span);
    if left >= SUPERPAGE_ENTRIES && aligned(SUPERPAGE_ENTRIES) {
        (SUPERPAGE_ENTRIES, SUPERPAGE)
    } else if left >= BIGPAGE_ENTRIES && aligned(BIGPAGE_ENTRIES) {
        (BIGPAGE_ENTRIES, BIGPAGE)
    } else {
        (1, 0)
    }
}

/// Map `runs`, each a physical address and a length, back to back from
/// `iova` where nothing is mapped, and make them visible to the walker as
/// one. Nothing is written unless every run can be; a refused write-back
/// takes back what was written, answering [`IommuError::Unconfirmed`] where
/// the walker may still see it.
pub(crate) fn map(
    memory: &TableMemory<'_>,
    table: &Block32,
    cap_mib: u32,
    iova: u64,
    runs: impl Iterator<Item = (u64, u64)> + Clone,
    access: Access,
) -> Result<(), IommuError> {
    if !access.read() {
        return Err(IommuError::OutOfRange);
    }
    let mut len: u64 = 0;
    for (phys, bytes) in runs.clone() {
        let frames_end = (phys / IO_PAGE_SIZE).checked_add(bytes / IO_PAGE_SIZE);
        if bytes == 0
            || !bytes.is_multiple_of(IO_PAGE_SIZE)
            || !phys.is_multiple_of(IO_PAGE_SIZE)
            || frames_end.is_none_or(|end| end > u64::from(FRAME) + 1)
        {
            return Err(IommuError::OutOfRange);
        }
        len = len.checked_add(bytes).ok_or(IommuError::OutOfRange)?;
    }
    let (first, count) = span(iova, len, cap_mib)?;
    let entries = memory.entries32(table)?;
    for index in first..first + count {
        if entries.read(index)? & VALID != 0 {
            return Err(IommuError::AlreadyMapped);
        }
    }
    let flags = VALID | if access.write() { WRITABLE } else { 0 };
    let written = write_runs(&entries, first, runs, flags)
        .and_then(|()| memory.publish_block32(table, first, count));
    if let Err(err) = written {
        return Err(take_back(memory, table, &entries, first, count, err));
    }
    tairix_dma_barrier::dma_wmb();
    Ok(())
}

/// Write the entries of `runs` from entry `first`, each run's marks laid
/// from its own start.
fn write_runs(
    entries: &Entries32<'_>,
    first: usize,
    runs: impl Iterator<Item = (u64, u64)>,
    flags: u32,
) -> Result<(), IommuError> {
    let mut start = first;
    for (phys, bytes) in runs {
        let frame = usize::try_from(phys / IO_PAGE_SIZE).map_err(|_| IommuError::OutOfRange)?;
        let count = usize::try_from(bytes / IO_PAGE_SIZE).map_err(|_| IommuError::OutOfRange)?;
        let mut at = 0;
        while at < count {
            let (span, mark) = run_at(start, frame, at, count - at);
            for page in at..at + span {
                let named = u32::try_from(frame + page).map_err(|_| IommuError::OutOfRange)?;
                entries.write(start + page, flags | mark | named)?;
            }
            at += span;
        }
        start += count;
    }
    Ok(())
}

/// Clear entries `[first, first + count)`, absent before a map wrote them,
/// and answer `err`, or [`IommuError::Unconfirmed`] where the clearing could
/// not be written back.
fn take_back(
    memory: &TableMemory<'_>,
    table: &Block32,
    entries: &Entries32<'_>,
    first: usize,
    count: usize,
    err: IommuError,
) -> IommuError {
    let cleared = (first..first + count)
        .try_for_each(|index| entries.write(index, 0))
        .and_then(|()| memory.publish_block32(table, first, count));
    if cleared.is_ok() {
        err
    } else {
        IommuError::Unconfirmed
    }
}

/// Whether removal ending or starting at entry `index` of `table` would cut a
/// run a map installed whole.
fn cuts(table: &Block32, entries: &Entries32<'_>, index: usize) -> Result<bool, IommuError> {
    if index >= table.entries() {
        return Ok(false);
    }
    let entry = entries.read(index)?;
    Ok(
        (entry & SUPERPAGE != 0 && !index.is_multiple_of(SUPERPAGE_ENTRIES))
            || (entry & BIGPAGE != 0 && !index.is_multiple_of(BIGPAGE_ENTRIES)),
    )
}

/// Remove `[iova, iova + len)` of the table, whole runs only, and make the
/// removal visible to the walker: a refused write-back answers, the walker
/// perhaps still seeing what was removed.
pub(crate) fn unmap(
    memory: &TableMemory<'_>,
    table: &Block32,
    cap_mib: u32,
    iova: u64,
    len: u64,
) -> Result<(), IommuError> {
    let (first, count) = span(iova, len, cap_mib)?;
    let entries = memory.entries32(table)?;
    for index in first..first + count {
        if entries.read(index)? & VALID == 0 {
            return Err(IommuError::NotMapped);
        }
    }
    if cuts(table, &entries, first)? || cuts(table, &entries, first + count)? {
        return Err(IommuError::Split);
    }
    for index in first..first + count {
        entries.write(index, 0)?;
    }
    memory.publish_block32(table, first, count)?;
    tairix_dma_barrier::dma_wmb();
    Ok(())
}
