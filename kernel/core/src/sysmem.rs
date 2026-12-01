//! The physical memory no device window may name.
//!
//! A window over memory — a firmware description placing a device there, or a
//! bus driver's child inside its window — would hand the driver granted it the
//! frames of the kernel and of every other process, mapped with device
//! attributes that contradict the CPU's own mappings of them. So a window is
//! granted only where none of its pages holds memory, or where all of them lie
//! in memory the kernel itself gave a device.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_kernel_mem::PAGE_SIZE;

const PAGE: u64 = PAGE_SIZE as u64;

/// Every physical range that is memory of any kind — RAM the kernel takes,
/// RAM firmware keeps, the kernel image — and the parts of it the kernel gave
/// a device.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemMemory {
    /// Whole pages, ascending and coalesced; `None` where the boot could not
    /// describe memory, which admits no window at all.
    memory: Option<Vec<Range<u64>>>,
    /// Whole pages a device was given.
    dedicated: Vec<Range<u64>>,
}

impl SystemMemory {
    /// Memory the boot could not describe, which admits no window.
    #[must_use]
    pub const fn undescribed() -> Self {
        Self {
            memory: None,
            dedicated: Vec::new(),
        }
    }

    /// `memory`, every range of it memory of some kind, with `dedicated` the
    /// parts the kernel gave a device.
    ///
    /// A range of memory counts every page it touches. A dedicated range
    /// counts only where it is whole pages: a page it shares with other memory
    /// would hand that memory over with it. No memory at all describes no
    /// machine, so it is undescribed.
    #[must_use]
    pub fn new(mut memory: Vec<Range<u64>>, mut dedicated: Vec<Range<u64>>) -> Self {
        memory.retain(|range| range.start < range.end);
        for range in &mut memory {
            *range = pages_of(range.start, range.end);
        }
        memory.sort_unstable_by_key(|range| range.start);
        memory.dedup_by(|next, kept| {
            let joins = next.start <= kept.end;
            if joins {
                kept.end = kept.end.max(next.end);
            }
            joins
        });
        if memory.is_empty() {
            return Self::undescribed();
        }
        dedicated.retain(|range| {
            range.start < range.end && range.start % PAGE == 0 && range.end % PAGE == 0
        });
        Self {
            memory: Some(memory),
            dedicated,
        }
    }

    /// The memory, whole pages ascending, or `None` where the boot could not
    /// describe it.
    #[must_use]
    pub fn ranges(&self) -> Option<&[Range<u64>]> {
        self.memory.as_deref()
    }

    /// Whether a window of `len` bytes at `base` may be granted: none of the
    /// pages it touches holds memory, or all of them lie in one range a device
    /// was given.
    ///
    /// A window names at least the byte at its base, and one running past the
    /// top of the address space names more than it can bound.
    #[must_use]
    pub fn admits(&self, base: u64, len: u64) -> bool {
        let Some(memory) = &self.memory else {
            return false;
        };
        let Some(end) = base.checked_add(len.max(1)) else {
            return false;
        };
        let pages = pages_of(base, end);
        let first = memory.partition_point(|range| range.end <= pages.start);
        let over_memory = memory
            .get(first)
            .is_some_and(|range| range.start < pages.end);
        !over_memory
            || self
                .dedicated
                .iter()
                .any(|given| given.start <= pages.start && pages.end <= given.end)
    }
}

/// The test machine's memory: RAM at 8 GiB to 12 GiB, clear of every window
/// the tests grant.
#[cfg(test)]
pub(crate) fn test_memory() -> SystemMemory {
    SystemMemory::new(alloc::vec![0x2_0000_0000..0x3_0000_0000], Vec::new())
}

/// The whole pages `[start, end)` touches, running to the top of the address
/// space where the last cannot be rounded up.
fn pages_of(start: u64, end: u64) -> Range<u64> {
    start & !(PAGE - 1)..end.checked_next_multiple_of(PAGE).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    const RAM: Range<u64> = 0x4000_0000..0x8000_0000;

    /// The ranges `spans` names, start and end, as a firmware map gives them.
    fn ranges(spans: &[(u64, u64)]) -> Vec<Range<u64>> {
        spans.iter().map(|&(start, end)| start..end).collect()
    }

    fn ram() -> SystemMemory {
        SystemMemory::new(vec![RAM, 0x1_0000_0000..0x1_4000_0000], Vec::new())
    }

    #[test]
    fn a_window_clear_of_memory_is_admitted_and_one_touching_it_is_not() {
        let memory = ram();
        assert!(memory.admits(0x0900_0000, 0x1000));
        assert!(memory.admits(0x8000_0000, 0x1000_0000));
        assert!(!memory.admits(0x4100_0000, 0x1000), "inside");
        assert!(!memory.admits(0x3FFF_F000, 0x2000), "across the start");
        assert!(!memory.admits(0x7FFF_F000, 0x2000), "across the end");
        assert!(!memory.admits(0x3000_0000, 0x2000_0000), "around a bank");
        assert!(!memory.admits(0x1_2000_0000, 0x10), "the second bank");
    }

    /// A window is mapped a page at a time, so the page it shares with memory
    /// is memory it would hand over.
    #[test]
    fn a_window_sharing_a_page_with_memory_is_refused() {
        let memory = SystemMemory::new(ranges(&[(0x9_F800, 0x10_0000)]), Vec::new());
        assert!(
            !memory.admits(0x9_F000, 0x100),
            "below it in its first page"
        );
        assert!(memory.admits(0x9_E000, 0x1000), "the page before");
        let above = SystemMemory::new(ranges(&[(0x2000, 0x2100)]), Vec::new());
        assert!(!above.admits(0x2F00, 0x100), "above it in its last page");
        assert!(above.admits(0x3000, 0x100));
    }

    #[test]
    fn an_empty_or_wrapping_window_names_the_memory_at_its_base() {
        let memory = ram();
        assert!(!memory.admits(0x4000_0000, 0), "empty, at memory");
        assert!(memory.admits(0x9000_0000, 0), "empty, clear of it");
        assert!(!memory.admits(u64::MAX - 0xFFF, 0x2000), "wraps");
        assert!(!memory.admits(u64::MAX, 1), "ends past the address space");
    }

    #[test]
    fn ranges_are_coalesced_whole_pages_in_ascending_order() {
        let memory = SystemMemory::new(
            ranges(&[
                (0x3000, 0x3800),
                (0x1000, 0x1001),
                (0x5010, 0x5010),
                (0x7000, 0x6000),
                (0x2100, 0x2200),
                (0x1800, 0x2010),
            ]),
            Vec::new(),
        );
        assert_eq!(memory.ranges(), Some(&ranges(&[(0x1000, 0x4000)])[..]));
        let top = SystemMemory::new(ranges(&[(u64::MAX - 0x10, u64::MAX)]), Vec::new());
        assert_eq!(
            top.ranges(),
            Some(&ranges(&[(u64::MAX - 0xFFF, u64::MAX)])[..])
        );
        assert!(!top.admits(u64::MAX - 0x800, 0x10));
    }

    #[test]
    fn memory_given_a_device_admits_a_window_within_it_alone() {
        let surface = 0x4200_0000..0x4230_0000;
        let memory = SystemMemory::new(ranges(&[(RAM.start, RAM.end)]), vec![surface.clone()]);
        assert!(memory.admits(surface.start, surface.end - surface.start));
        assert!(memory.admits(0x4210_0000, 0x10), "a part of it");
        assert!(
            !memory.admits(surface.start - 0x1000, 0x2000),
            "into the memory before it"
        );
        assert!(
            !memory.admits(surface.end - 0x10, 0x20),
            "into the memory after it"
        );
    }

    /// A part-page dedication would give the device the rest of its pages.
    #[test]
    fn a_dedication_that_is_not_whole_pages_gives_nothing() {
        let memory = SystemMemory::new(
            ranges(&[(RAM.start, RAM.end)]),
            vec![0x4200_0010..0x4230_0000, 0x4300_0000..0x4300_0800],
        );
        assert!(!memory.admits(0x4200_1000, 0x1000));
        assert!(!memory.admits(0x4300_0000, 0x800));
    }

    #[test]
    fn undescribed_memory_admits_no_window() {
        assert!(!SystemMemory::undescribed().admits(0x0900_0000, 0x1000));
        assert_eq!(SystemMemory::undescribed().ranges(), None);
    }

    #[test]
    fn a_description_of_no_memory_is_undescribed() {
        let empty = SystemMemory::new(Vec::new(), Vec::new());
        assert_eq!(empty, SystemMemory::undescribed());
        assert!(!empty.admits(0x0900_0000, 0x1000));
        let nothing = 0x1000..0x1000;
        let empty_ranges = SystemMemory::new(Vec::from([nothing]), Vec::new());
        assert_eq!(empty_ranges, SystemMemory::undescribed());
    }
}
