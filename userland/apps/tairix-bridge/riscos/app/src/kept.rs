//! Files handed over to run in a session whose HostFS worker has not started
//! (`plans/RISCOS-EMULATOR.md` §15.3): each kept for its own session, in the
//! order it came, until that worker takes them or the session is let go.

use alloc::vec::Vec;

/// A session, by the order the front end made it in: never used again.
pub type SessionId = u64;

/// Files `F` kept for sessions whose HostFS worker has not started.
pub struct Kept<F> {
    files: Vec<(SessionId, F)>,
}

/// Nothing kept.
impl<F> Default for Kept<F> {
    fn default() -> Self {
        Self { files: Vec::new() }
    }
}

impl<F> Kept<F> {
    /// `file` kept for `session`.
    ///
    /// # Errors
    ///
    /// `file`, back, where there is no room to keep it.
    pub fn keep(&mut self, session: SessionId, file: F) -> Result<(), F> {
        if self.files.try_reserve(1).is_err() {
            return Err(file);
        }
        self.files.push((session, file));
        Ok(())
    }

    /// Each file kept for `session`, in the order it came, taken out for
    /// `each`; every other session's stay as they were.
    pub fn take(&mut self, session: SessionId, mut each: impl FnMut(F)) {
        for (_, file) in self.files.extract_if(.., |(kept, _)| *kept == session) {
            each(file);
        }
    }

    /// The files kept for `session` let go.
    pub fn forget(&mut self, session: SessionId) {
        self.files.retain(|(kept, _)| *kept != session);
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn taken(kept: &mut Kept<char>, session: SessionId) -> Vec<char> {
        let mut files = Vec::new();
        kept.take(session, |file| files.push(file));
        files
    }

    #[test]
    fn a_session_takes_its_own_files_in_the_order_they_came() {
        let mut kept = Kept::default();
        for (session, file) in [(1, 'a'), (2, 'b'), (1, 'c'), (3, 'd'), (1, 'e')] {
            kept.keep(session, file).unwrap();
        }
        assert_eq!(taken(&mut kept, 1), ['a', 'c', 'e']);
        assert!(taken(&mut kept, 1).is_empty(), "taken once");
        assert_eq!(taken(&mut kept, 3), ['d']);
        assert_eq!(taken(&mut kept, 2), ['b']);
    }

    #[test]
    fn a_session_let_go_loses_its_own_files_and_no_other_s() {
        let mut kept = Kept::default();
        for (session, file) in [(1, 'a'), (2, 'b'), (1, 'c')] {
            kept.keep(session, file).unwrap();
        }
        kept.forget(1);
        assert!(taken(&mut kept, 1).is_empty());
        assert_eq!(taken(&mut kept, 2), ['b']);
    }
}
