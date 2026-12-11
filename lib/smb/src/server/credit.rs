//! The credit window (MS-SMB2 §3.3.1.1): which message ids a client may send
//! with now, each usable once.
//!
//! An id is usable when it lies within the window the server has granted and
//! has not been used. The window's low edge moves past every id used
//! contiguously, so a client may send out of order within it but never reuse
//! an id — which is also what makes a replayed message, sealed or not, fail
//! here.

use crate::SmbError;

/// The most credits a client may hold at once: a fixed bound on the ids the
/// window tracks.
pub const MAX_CREDITS: u16 = 512;

const WORDS: usize = MAX_CREDITS as usize / 64;

/// The ids granted and not yet used.
#[derive(Clone, Debug)]
pub struct Window {
    /// The lowest id not yet used.
    low: u64,
    /// How many ids from `low` are granted.
    size: u16,
    /// Which of those are used, bit `i` for `low + i`, as a ring from `base`.
    used: [u64; WORDS],
    base: usize,
}

impl Window {
    /// The window a connection starts with: id zero, for its `NEGOTIATE`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            low: 0,
            size: 1,
            used: [0; WORDS],
            base: 0,
        }
    }

    /// Ids granted and not yet used: the credits the client holds.
    #[must_use]
    pub fn available(&self) -> u16 {
        let used: u32 = self.used.iter().map(|word| word.count_ones()).sum();
        self.size - u16::try_from(used).unwrap_or(self.size)
    }

    /// Use the `charge` ids from `first`.
    ///
    /// # Errors
    ///
    /// [`SmbError::NoCredit`] for an id outside the window or used before:
    /// the request is refused whole and nothing is used.
    pub fn consume(&mut self, first: u64, charge: u16) -> Result<(), SmbError> {
        let charge = charge.max(1);
        let offset = first
            .checked_sub(self.low)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or(SmbError::NoCredit)?;
        let end = offset
            .checked_add(usize::from(charge))
            .filter(|&end| end <= usize::from(self.size))
            .ok_or(SmbError::NoCredit)?;
        if (offset..end).any(|bit| self.is_used(bit)) {
            return Err(SmbError::NoCredit);
        }
        for bit in offset..end {
            self.mark(bit);
        }
        while self.size > 0 && self.is_used(0) {
            self.clear(0);
            self.base = (self.base + 1) % (WORDS * 64);
            self.low += 1;
            self.size -= 1;
        }
        Ok(())
    }

    /// Grant up to `asked` more credits within the bound, and at least one
    /// when the client would otherwise hold none: the credits granted.
    pub fn grant(&mut self, asked: u16) -> u16 {
        let room = MAX_CREDITS - self.size;
        let floor = u16::from(self.available() == 0);
        let granted = asked.max(floor).min(room);
        self.size += granted;
        granted
    }

    fn slot(&self, bit: usize) -> (usize, u64) {
        let at = (self.base + bit) % (WORDS * 64);
        (at / 64, 1 << (at % 64))
    }

    fn is_used(&self, bit: usize) -> bool {
        let (word, mask) = self.slot(bit);
        self.used[word] & mask != 0
    }

    fn mark(&mut self, bit: usize) {
        let (word, mask) = self.slot(bit);
        self.used[word] |= mask;
    }

    fn clear(&mut self, bit: usize) {
        let (word, mask) = self.slot(bit);
        self.used[word] &= !mask;
    }
}

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{Window, MAX_CREDITS};
    use crate::SmbError;

    #[test]
    fn a_connection_starts_with_the_one_id_its_negotiate_uses() {
        let mut window = Window::new();
        assert_eq!(window.available(), 1);
        assert_eq!(window.consume(1, 1), Err(SmbError::NoCredit));
        window.consume(0, 0).expect("id zero");
        assert_eq!(window.available(), 0);
        assert_eq!(window.consume(0, 1), Err(SmbError::NoCredit), "used once");
        assert_eq!(window.grant(0), 1, "never left with none");
        window.consume(1, 1).expect("the granted id");
    }

    #[test]
    fn ids_are_used_once_in_any_order_within_the_window() {
        let mut window = Window::new();
        window.consume(0, 1).expect("negotiate");
        assert_eq!(window.grant(8), 8);
        window.consume(5, 1).expect("out of order");
        window.consume(1, 4).expect("a multi-credit request");
        assert_eq!(window.consume(3, 1), Err(SmbError::NoCredit), "used");
        assert_eq!(window.consume(5, 1), Err(SmbError::NoCredit), "used");
        assert_eq!(
            window.consume(8, 2),
            Err(SmbError::NoCredit),
            "past the window"
        );
        assert_eq!(window.available(), 3);
        window.consume(6, 3).expect("the rest");
        assert_eq!(window.available(), 0);
        assert_eq!(window.consume(u64::MAX, 1), Err(SmbError::NoCredit));
    }

    #[test]
    fn grants_stop_at_the_bound_and_the_window_slides_past_it() {
        let mut window = Window::new();
        window.consume(0, 1).expect("negotiate");
        assert_eq!(window.grant(u16::MAX), MAX_CREDITS);
        assert_eq!(window.grant(1), 0, "at the bound");
        let mut next = 1;
        for _ in 0..10 {
            window.consume(next, 64).expect("a whole credit run");
            next += 64;
            assert_eq!(window.grant(64), 64);
        }
        assert_eq!(window.available(), MAX_CREDITS);
        // A hole holds the low edge: the ids past it stay tracked.
        window.consume(next + 1, 100).expect("leaving a hole");
        assert_eq!(window.grant(512), 0, "the window is full");
        window.consume(next, 1).expect("the hole");
        assert_eq!(window.grant(512), 101);
    }
}
