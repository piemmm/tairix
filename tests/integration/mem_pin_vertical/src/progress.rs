//! The four-CPU run's give-up policy.
//!
//! The controller spins on the boot CPU while the caller runs on the others,
//! so how many controller iterations pass per unit of progress is the host's
//! scheduling of the vCPU threads. A budget of total iterations would measure
//! that, and a busy host would declare a healthy run wedged; only a run of
//! consecutive iterations with no progress at all gives up.

/// Consecutive-no-progress give-up counter.
pub(crate) struct StallGuard {
    /// Number of back-to-back no-progress observations that means wedged.
    limit: u64,
    /// No-progress observations since the last one that made progress.
    idle: u64,
}

impl StallGuard {
    /// A guard that declares a deadlock after `limit` consecutive no-progress
    /// observations. `limit` is clamped to at least one so a zero can never
    /// make the guard fire before any work has even been attempted.
    pub(crate) const fn new(limit: u64) -> Self {
        Self {
            limit: if limit == 0 { 1 } else { limit },
            idle: 0,
        }
    }

    /// Record one controller iteration. `progressed` is whether the workload
    /// advanced this iteration. Returns `true` once `limit` consecutive
    /// no-progress iterations have elapsed — the point at which the workload
    /// is genuinely wedged and the driver must give up. A single progressing
    /// iteration resets the run, so a slow-but-live workload never trips it.
    pub(crate) fn observe(&mut self, progressed: bool) -> bool {
        if progressed {
            self.idle = 0;
            false
        } else {
            self.idle += 1;
            self.idle >= self.limit
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StallGuard;

    #[test]
    fn a_perpetually_progressing_workload_never_gives_up() {
        let mut guard = StallGuard::new(4);
        // Far more iterations than the limit: because every one makes
        // progress, the guard must never fire, no matter how long it runs.
        for _ in 0..10_000 {
            assert!(!guard.observe(true));
        }
    }

    #[test]
    fn only_a_full_run_of_no_progress_gives_up() {
        let mut guard = StallGuard::new(3);
        assert!(!guard.observe(false));
        assert!(!guard.observe(false));
        // The third consecutive no-progress observation reaches the limit.
        assert!(guard.observe(false));
    }

    #[test]
    fn any_progress_resets_the_stall_run() {
        let mut guard = StallGuard::new(3);
        assert!(!guard.observe(false));
        assert!(!guard.observe(false));
        // One progressing iteration clears the run, so it now takes another
        // full `limit` of no-progress observations to trip — proving the
        // give-up measures a *sustained* stall, not a total count.
        assert!(!guard.observe(true));
        assert!(!guard.observe(false));
        assert!(!guard.observe(false));
        assert!(guard.observe(false));
    }

    #[test]
    fn a_zero_limit_is_clamped_to_one() {
        let mut guard = StallGuard::new(0);
        // Clamped to one: the very first no-progress observation fires, and a
        // progressing one never does.
        assert!(!guard.observe(true));
        assert!(guard.observe(false));
    }
}
