//! The reclaimer thread, run as a kernel task of a host boot.

extern crate std;

use alloc::boxed::Box;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use tairix_kernel_core::kthread::YieldHandle;
use tairix_kernel_core::memstats::{MemStats, PressureBandWake};
use tairix_kernel_core::test_boot::HostBoot;
use tairix_kernel_core::test_cache::{counted_ram, promise_all_but, Hoard};
use tairix_kernel_core::test_sink::TestSink;
use tairix_kernel_core::waitq::{drain_pending_wakes, park_calling_task, wait_arch, WaitQueue};
use tairix_reclaim::ReclaimClass;

use super::reclaimer;

/// A host task's park, as the kthread runtime's is. Once `stopped`, it unwinds
/// out of the body, the one way to end one that never returns.
struct HostYield<'a> {
    stopped: &'a dyn Fn() -> bool,
}

impl YieldHandle for HostYield<'_> {
    fn yield_now(&mut self) {}

    fn park(&mut self) {
        let _ = park_calling_task();
        if (self.stopped)() {
            resume_unwind(Box::new("stopped"));
        }
    }
}

/// Statistics whose band wakes a queue of the test's own.
fn stats_of_its_own() -> &'static MemStats {
    let queue: &'static WaitQueue = tairix_kernel_core::forever(Box::new(WaitQueue::new()));
    let band_wake = tairix_kernel_core::forever(Box::new(PressureBandWake::of(queue)));
    tairix_kernel_core::forever(Box::new(MemStats::waking(band_wake)))
}

/// The wakes flagged on the system's queues, performed by another test's boot as
/// one running beside this may.
fn drain_as_a_sibling() {
    let sibling = std::thread::spawn(|| {
        let _boot = HostBoot::claim();
        drain_pending_wakes()
    });
    sibling.join().expect("a sibling's boot");
}

/// A cache nothing is using shrinks when the band deepens, and nothing runs
/// while it does not.
///
/// Regression: a cache shrank only as it was next used, so one lying idle kept
/// its memory at any pressure; and this waited on the system's own queue, whose
/// wake a sibling test's boot could take.
#[test]
fn an_idle_cache_shrinks_as_the_band_deepens() {
    let boot = HostBoot::claim();
    let audit: &'static TestSink = tairix_kernel_core::forever(Box::new(TestSink::new()));
    let frames = counted_ram(4096);
    let stats = stats_of_its_own();
    let pressure = stats.system_pressure(frames);
    let idle = Hoard::registered(stats, ReclaimClass::TransformCache, frames, 1000);
    let service = boot.spawn_until_stopped(move |stopped| {
        let mut yielder = HostYield { stopped };
        let ended = catch_unwind(AssertUnwindSafe(|| reclaimer(&mut yielder, stats, audit)));
        assert!(ended.is_err(), "it runs until stopped");
    });
    boot.until_blocked(service.id());
    assert_eq!(idle.lock().pages(), 1000, "plenty is free");

    promise_all_but(frames, 0);
    pressure.sample();
    drain_as_a_sibling();
    let arch = wait_arch().expect("a boot's task");
    let queue = stats.reclaim_waitq();
    assert!(queue.perform_flagged(arch), "the band's move is flagged");
    boot.until_blocked(service.id());
    assert_eq!(idle.lock().pages(), 0);
    assert!(audit.snapshot().is_empty());
    service.stop();
}

/// A reclaimer that cannot wait to be woken says so and ends, rather than
/// spin for a band to move.
#[test]
fn a_reclaimer_that_cannot_park_says_so_and_ends() {
    let audit = TestSink::new();
    let mut yielder = HostYield { stopped: &|| false };
    reclaimer(&mut yielder, &MemStats::new(), &audit);
    let events = audit.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, super::RECLAIMER_UNAVAILABLE);
    assert_eq!(events[0].fields[0].1, "reclaimer_cannot_park");
}
