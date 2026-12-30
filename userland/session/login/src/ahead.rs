//! Starting an accepted account's desktop while its login screen still fades.
//!
//! A desktop has a second's work before its first frame — its program to load, the
//! stores to read, itself to lay out — and need hold no screen for any of it, while
//! the login screen keeps the seat until it has faded to black. So the authority
//! starts the desktop with the verdict, and calls it to the screen once the login
//! screen is gone (`plans/NEW-DESKTOP-LOGIN.md` G4.2).

use alloc::string::{String, ToString};

/// What a desktop started ahead waits on. Dropped without a call, it tells the
/// desktop to leave.
pub trait Call {
    /// Call the desktop to the screen.
    fn call(self);
}

/// A desktop started ahead, waiting to be called.
struct Waiting<C> {
    login_name: String,
    pid: i64,
    call: C,
}

/// The desktop one graphical round started ahead, if it has.
pub struct Ahead<C> {
    waiting: Option<Waiting<C>>,
}

impl<C> Default for Ahead<C> {
    fn default() -> Self {
        Self { waiting: None }
    }
}

impl<C: Call> Ahead<C> {
    /// The login screen was told `login_name` is who they say: `start` that
    /// account's desktop, unless one already waits for it or the account
    /// `resumes` a session it left running.
    ///
    /// Answers the process of a desktop let go because the login screen named
    /// another account before, which leaves by itself and is the caller's to
    /// collect. A refused `start` leaves nothing waiting: the desktop is then
    /// started once the screen is free, and its refusal stated there.
    pub fn accepted(
        &mut self,
        login_name: &str,
        resumes: bool,
        start: impl FnOnce() -> Option<(i64, C)>,
    ) -> Option<i64> {
        if self.waits_for(login_name) {
            return None;
        }
        let let_go = self.waiting.take().map(|waiting| waiting.pid);
        if !resumes {
            self.waiting = start().map(|(pid, call)| Waiting {
                login_name: login_name.to_string(),
                pid,
                call,
            });
        }
        let_go
    }

    /// Call `login_name`'s desktop to the screen, answering its process, or
    /// `None` where none waits for that account.
    pub fn call(&mut self, login_name: &str) -> Option<i64> {
        if !self.waits_for(login_name) {
            return None;
        }
        let Waiting { pid, call, .. } = self.waiting.take()?;
        call.call();
        Some(pid)
    }

    fn waits_for(&self, login_name: &str) -> bool {
        self.waiting
            .as_ref()
            .is_some_and(|waiting| waiting.login_name == login_name)
    }
}

#[cfg(test)]
#[path = "ahead_tests.rs"]
mod tests;
