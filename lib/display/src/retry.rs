//! Asking a display again whose device was late with what it was last asked.

use tairix_abi::{DriverError, NANOS_PER_SEC_U64};

/// The longest a display whose device is late goes unasked for what it is owed.
pub const RETRY_WITHIN_NS: u64 = NANOS_PER_SEC_U64;

/// When a display whose device did not answer, or was behind, is asked for
/// anything again: soon at first, then less and less often while it stays so.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Retry {
    next: Option<Asking>,
}

/// The next asking, and how long after the last it comes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Asking {
    due_ns: u64,
    wait_ns: u64,
}

impl Retry {
    /// A display owed nothing it was asked for.
    #[must_use]
    pub const fn new() -> Self {
        Self { next: None }
    }

    /// Whether `refusal` of a display's says only that its device is late, so
    /// that what was asked may be done yet.
    #[must_use]
    pub const fn is_late(refusal: DriverError) -> bool {
        matches!(refusal, DriverError::DeviceOffline | DriverError::Busy)
    }

    /// The device was late at `now_ns`: its display is asked again `first_ns`
    /// later, or, late the last time too, twice as long after as then, up to
    /// [`RETRY_WITHIN_NS`].
    pub fn late(&mut self, now_ns: u64, first_ns: u64) {
        let wait_ns = self.next.map_or(first_ns, |last| {
            last.wait_ns.saturating_mul(2).min(RETRY_WITHIN_NS)
        });
        self.next = Some(Asking {
            due_ns: now_ns.saturating_add(wait_ns),
            wait_ns,
        });
    }

    /// The display is owed nothing more.
    pub fn clear(&mut self) {
        self.next = None;
    }

    /// Nanoseconds from `now_ns` until the display is asked again, where it is
    /// to be.
    #[must_use]
    pub fn due_in(&self, now_ns: u64) -> Option<u64> {
        let next = self.next?;
        Some(next.due_ns.saturating_sub(now_ns))
    }

    /// Whether the display is asked for nothing at `now_ns`, its next asking yet
    /// to come.
    #[must_use]
    pub fn waits(&self, now_ns: u64) -> bool {
        self.due_in(now_ns).is_some_and(|left| left != 0)
    }
}

#[cfg(test)]
#[path = "retry_tests.rs"]
mod tests;
