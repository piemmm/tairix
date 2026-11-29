//! What the QEMU verticals' user programs share.
//!
//! A parent role starts each child role by its registry path and requires the
//! status the child's role must end with; each step that can go wrong reports
//! an exit code of its own, so the vertical's transcript names it.
//!
//! The program-side items are freestanding-only; a host build compiles the
//! crate's pure part alone.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![cfg_attr(freestanding, no_std)]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// How a child the parent started went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildFailure {
    /// `spawn` refused the path.
    Spawn,
    /// `wait` refused the child.
    Wait,
    /// The child ended with another status.
    Status,
}

impl ChildFailure {
    /// The codes one child's failures take.
    pub const CODES: i32 = 3;

    /// The exit code reporting this failure for the child whose codes start
    /// at `base`: `base`, `base + 1` or `base + 2`.
    #[must_use]
    pub const fn code(self, base: i32) -> i32 {
        match self {
            Self::Spawn => base,
            Self::Wait => base + 1,
            Self::Status => base + 2,
        }
    }
}

/// Start the child registered at `path` and reap it, requiring it to end with
/// `expected`.
///
/// # Errors
///
/// The step that went wrong.
#[cfg(freestanding)]
pub fn run_child(path: &str, expected: i32) -> Result<(), ChildFailure> {
    let pid = tairix_rt::spawn(path.as_bytes());
    if pid <= 0 {
        return Err(ChildFailure::Spawn);
    }
    let mut status = 0i32;
    if tairix_rt::wait_exit(pid, &mut status) < 0 {
        return Err(ChildFailure::Wait);
    }
    if status != expected {
        return Err(ChildFailure::Status);
    }
    Ok(())
}

/// Run each of `children`, a registry path and the status it must end with,
/// in turn: the code of the first failure, each child's codes [`CODES`] past
/// the one before's from `base`, or zero when every child ended as it must.
///
/// [`CODES`]: ChildFailure::CODES
#[cfg(freestanding)]
#[must_use]
pub fn run_children(base: i32, children: &[(&str, i32)]) -> i32 {
    let mut codes = base;
    for &(path, expected) in children {
        if let Err(failure) = run_child(path, expected) {
            return failure.code(codes);
        }
        codes += ChildFailure::CODES;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::ChildFailure;

    #[test]
    fn each_failure_reports_its_own_code_from_the_base() {
        let codes = [
            ChildFailure::Spawn,
            ChildFailure::Wait,
            ChildFailure::Status,
        ]
        .map(|failure| failure.code(10));
        assert_eq!(codes, [10, 11, 12]);
    }
}
