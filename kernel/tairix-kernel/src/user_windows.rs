//! Sizing policy for a task's *dynamic* user virtual windows: the
//! non-`FIXED` anonymous window, the heap region above it that the runtime's
//! heap is told of, the window code installed from another process lands in,
//! and the demand-paged file-mapping window above that.
//!
//! The windows' *base* anchor and the other user-space layout offsets live
//! in [`crate::spawn_layout`]; their *sizes* live here so the pure arithmetic
//! is unit tested on the CI host without dragging the freestanding-only
//! layout constants into the host build. Each port computes the split from
//! its own user-VA ceiling (`USER_VA_TOP`) and hands the windows to
//! [`tairix_kernel_mem::LiveSpace`].
//!
//! Every window is address space, which costs no RAM until a page in it is
//! backed. RAM is bounded where it is spent: a `mem_map` commits its whole
//! extent when it is placed, a growable stack commits a page per growth step,
//! and installed code commits as it lands, each against the no-overcommit
//! budget. So no window is sized by RAM. One that was would bound only the
//! address a reservation names — and a thread's stack names its whole
//! `stack-bytes` bound while touching little of it, so a RAM-sized window
//! would cap a process's threads at RAM over that bound.
//!
//! * The **anonymous** window, the **heap region** and the **code** window
//!   each take a sixth of the address space above the anchor, floored at
//!   [`ANON_WINDOW_MIN_PAGES`] where a sixth is less.
//! * The **file-mapping** window takes the rest, at least half: a
//!   demand-paged file view is bounded by its file, never by RAM.
//!
//! Every window fails closed (deterministic OOM) at its reservation when its
//! address space is exhausted.

use tairix_abi::HeapRegion;
use tairix_kernel_mem::PAGE_SIZE;

/// Floor for each of the anonymous window, the heap region and the code
/// window, in pages (16 MiB), on an address space too small for a sixth of it
/// to reach that. Yields to a third of the span where even that cannot fit.
pub const ANON_WINDOW_MIN_PAGES: usize = 0x1000;

/// The dynamic-window split for one task: how many pages the anonymous
/// heap window spans, the heap region and the code window above it, and where
/// the file-mapping window above those begins and ends. Produced by
/// [`user_windows`]; consumed by every port's spawn path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserWindows {
    /// Pages of address space the non-`FIXED` anonymous-heap window spans,
    /// starting at the anchor the port passed in.
    pub anon_pages: usize,
    /// The address space set aside for the process's heap, directly above the
    /// anonymous-heap window and as large.
    pub heap: HeapRegion,
    /// Base of the window installed code lands in: the first page above the
    /// heap region's top.
    pub code_base: u64,
    /// Pages the code window spans, as many as the heap window.
    pub code_pages: usize,
    /// Base of the file-mapping window: the first page above the code
    /// window's top.
    pub file_base: u64,
    /// Pages of address space the file-mapping window spans — everything
    /// remaining up to the port's user-VA ceiling. Zero on a degenerate
    /// configuration with no room (the live space then refuses file
    /// mappings fail-closed rather than refusing to spawn).
    pub file_pages: usize,
    /// The port's user-VA ceiling the split was made below, which bounds every
    /// caller-placed reservation too.
    pub user_va_top: u64,
}

/// Split the user address space above `anon_window_base`, up to the port's
/// first non-addressable user virtual address `user_va_top`, between the
/// anonymous window, the heap region, the code window and the file-mapping
/// window.
///
/// `user_va_top` is supplied by each port: the paging mode dictates it, so it
/// is genuinely target-specific and this neutral policy never names an
/// architecture.
#[must_use]
pub fn user_windows(anon_window_base: u64, user_va_top: u64) -> UserWindows {
    let page = PAGE_SIZE as u64;
    let va_fit_pages = user_va_top.saturating_sub(anon_window_base) / page;
    // Three equal spans must fit above the base, so the floor yields to a
    // third of the span; a sixth each leaves the file window at least half.
    let floor = (ANON_WINDOW_MIN_PAGES as u64).min(va_fit_pages / 3);
    let share = (va_fit_pages / 6).max(floor);
    let heap = HeapRegion {
        base: anon_window_base + share * page,
        len: share * page,
    };
    let code_base = heap.base + heap.len;
    let file_pages = va_fit_pages - 3 * share;
    // The bare-metal ports are 64-bit, so these never truncate; clamp to
    // the platform word width rather than ever panicking on the cast.
    let share_pages = usize::try_from(share).unwrap_or(usize::MAX);
    UserWindows {
        anon_pages: share_pages,
        heap,
        code_base,
        code_pages: share_pages,
        file_base: code_base + share * page,
        file_pages: usize::try_from(file_pages).unwrap_or(usize::MAX),
        user_va_top,
    }
}

#[cfg(test)]
mod tests {
    use super::{user_windows, ANON_WINDOW_MIN_PAGES};
    use tairix_kernel_core::rlimit::DEFAULT_STACK_LIMIT_BYTES;
    use tairix_kernel_core::threads::thread_reserve_pages;
    use tairix_kernel_mem::PAGE_SIZE;

    // A representative per-port user-VA ceiling (aarch64's 512 GiB TTBR0
    // window); the exact value only has to be far above the window base.
    const USER_VA_TOP: u64 = 1 << 39;
    // The window sits 4 GiB above a notional image bias of 0 (the topmost
    // user region — `spawn_layout::ANON_WINDOW_OFFSET`).
    const BASE: u64 = 0x1_0000_0000;

    #[test]
    fn each_window_takes_a_sixth_and_the_file_window_the_rest() {
        let va_fit = (USER_VA_TOP - BASE) / PAGE_SIZE as u64;
        let sixth = va_fit / 6;
        let w = user_windows(BASE, USER_VA_TOP);
        assert_eq!(w.anon_pages as u64, sixth);
        assert_eq!(w.heap.base, BASE + sixth * PAGE_SIZE as u64);
        assert_eq!(w.heap.len, sixth * PAGE_SIZE as u64);
        assert_eq!(w.code_pages as u64, sixth);
        assert_eq!(w.file_pages as u64, va_fit - 3 * sixth);
        assert!(w.file_pages as u64 >= va_fit / 2);
    }

    #[test]
    fn a_process_holds_thousands_of_default_thread_stacks_whatever_the_ram() {
        // Sv39's user half, the smallest span any port runs. Each thread's
        // default stack reserves its whole `stack-bytes` bound and a guard
        // page; a window sized by RAM held one such stack on a 16 MiB machine.
        let w = user_windows(BASE, 1 << 38);
        let stacks = w.anon_pages as u64 / thread_reserve_pages(DEFAULT_STACK_LIMIT_BYTES);
        assert!(stacks >= 1000, "{stacks}");
    }

    #[test]
    fn the_heap_region_and_the_code_window_lie_between_the_anonymous_and_file_windows() {
        for top in [1 << 38, USER_VA_TOP, 1 << 47] {
            let w = user_windows(BASE, top);
            let anon_top = BASE + w.anon_pages as u64 * PAGE_SIZE as u64;
            assert_eq!(w.heap.base, anon_top, "{top:#x}");
            assert_eq!(w.heap.len, w.anon_pages as u64 * PAGE_SIZE as u64);
            assert_eq!(w.code_base, w.heap.base + w.heap.len);
            assert_eq!(w.code_pages, w.anon_pages);
            assert_eq!(
                w.file_base,
                w.code_base + w.code_pages as u64 * PAGE_SIZE as u64
            );
            let file_top = w.file_base + w.file_pages as u64 * PAGE_SIZE as u64;
            assert!(file_top <= top, "{top:#x}");
            assert!(w.heap.is_well_formed());
        }
    }

    #[test]
    fn a_span_whose_sixth_is_below_the_floor_gets_the_floor() {
        let top = BASE + 4 * ANON_WINDOW_MIN_PAGES as u64 * PAGE_SIZE as u64;
        let w = user_windows(BASE, top);
        assert_eq!(w.anon_pages, ANON_WINDOW_MIN_PAGES);
        assert_eq!(w.file_pages, ANON_WINDOW_MIN_PAGES);
    }

    #[test]
    fn clamped_to_addressable_user_space() {
        // A deliberately tiny VA window above the base: the three equal spans
        // can never exceed what the address space can hold (the floor yields
        // to a third of the span), and the file window keeps only what they
        // leave rather than wrapping.
        let tiny_top = BASE + 256 * PAGE_SIZE as u64;
        let w = user_windows(BASE, tiny_top);
        assert_eq!(w.anon_pages, 85);
        assert_eq!(
            w.code_base + w.code_pages as u64 * PAGE_SIZE as u64,
            w.file_base
        );
        assert_eq!(w.file_pages, 1);
        assert_eq!(w.file_base + PAGE_SIZE as u64, tiny_top);
    }

    #[test]
    fn degenerate_base_at_or_above_ceiling_yields_zero() {
        // A base at (or past) the user-VA top leaves no room: every window is
        // empty, which `LiveSpace::new` then rejects fail-closed for the
        // anonymous window (and skips for the file window) rather than
        // wrapping into a bogus span.
        let w = user_windows(USER_VA_TOP, USER_VA_TOP);
        assert_eq!(w.anon_pages, 0);
        assert_eq!(w.heap.len, 0);
        assert_eq!(w.code_pages, 0);
        assert_eq!(w.file_pages, 0);
        let w = user_windows(USER_VA_TOP + 1, USER_VA_TOP);
        assert_eq!(w.anon_pages, 0);
        assert_eq!(w.file_pages, 0);
    }
}
