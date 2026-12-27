//! The reclaimer kthread: the kernel task that shrinks every cache to the
//! memory-pressure band's targets as the band deepens, whether or not anything
//! is using it (`plans/SMARTRAM.md` SMART2).
//!
//! What is shrunk, how far and in what order is arch-neutral and lives in
//! [`tairix_kernel_core::reclaim`]. This admits one long-lived kthread that
//! parks on [`MemStats::reclaim_waitq`] between bands, so a machine with memory
//! to spare never runs it.
//!
//! Without it a cache still shrinks as it is next used, and still gives back
//! what a draw for a process is short of; only what lies idle holds its memory
//! until one of the two reaches it.

use tairix_kernel_core::kthread::YieldHandle;
use tairix_kernel_core::memstats::{MemStats, MEM_STATS};
use tairix_kernel_core::waitq::Parker;
use tairix_kernel_core::InitSpawnCtx;
use tairix_log::{Event, Field, FieldValue, Level, Sink};

/// Stable event id: the reclaimer is not running, so an idle cache holds its
/// memory until it is used or a draw wants it.
const RECLAIMER_UNAVAILABLE: tairix_log::EventId = tairix_log::EventId(4222);

/// Admit the reclaimer kthread.
pub fn start(ctx: &dyn InitSpawnCtx, audit: &'static (dyn Sink + Sync)) {
    let body = move |yielder: &mut dyn YieldHandle| reclaimer(yielder, &MEM_STATS, audit);
    if crate::unlock_orchestrate::admit_service(ctx, body).is_none() {
        unavailable(audit, "reclaimer_not_admitted");
    }
}

/// Settle the caches `stats` lists each time the band deepens, for the life of
/// the system.
///
/// Registered once, before the first look, so a band that moves between a
/// look and the park is not slept through.
fn reclaimer(yielder: &mut dyn YieldHandle, stats: &MemStats, audit: &dyn Sink) {
    let queue = stats.reclaim_waitq();
    let filed = Parker::current().is_some_and(|parker| parker.register(queue, None).is_ok());
    if !filed {
        unavailable(audit, "reclaimer_cannot_park");
        return;
    }
    loop {
        stats.settle_caches();
        yielder.park();
    }
}

/// Log that no idle cache is shrunk as the band deepens, naming a stable,
/// secret-free `cause`.
fn unavailable(audit: &dyn Sink, cause: &'static str) {
    tairix_log::log(
        audit,
        &Event {
            level: Level::Error,
            id: RECLAIMER_UNAVAILABLE,
            message: "reclaim: reclaimer not running; an idle cache keeps its memory until wanted",
            fields: &[Field {
                key: "cause",
                value: FieldValue::Str(cause),
            }],
        },
    );
}

#[cfg(test)]
#[path = "reclaim_service_tests.rs"]
mod tests;
