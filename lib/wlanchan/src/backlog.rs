//! The one rule events held for the wireless service are kept by, in a
//! radio's driver as at the service's port.
//!
//! An event that only states where something stands now — the signal, the
//! radio's power, a scan's end — supersedes the one of its kind still held,
//! and takes its place at the back, so a service that falls behind is told
//! the present, not the history. Past the bound the oldest handshake frame is
//! given up first, since its peer repeats it, then the oldest standing event;
//! an outcome — a join's end, a departure, a fault — only when nothing else is
//! held, since nothing tells it again. Every event given up is counted.

use alloc::collections::VecDeque;

use tairix_abi::driver::wlan_channel::WlanEvent;

/// What a held event states, and so how it gives way.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Holding {
    /// Where something stands now: a newer one of its kind replaces it.
    Standing(Standing),
    /// One frame of an exchange, which its peer repeats.
    Frame,
    /// An exchange's outcome, which nothing tells again.
    Outcome,
}

/// The kinds of standing event.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Standing {
    /// The signal.
    Signal,
    /// The radio's power.
    Radio,
    /// A scan's end.
    ScanDone,
}

/// How `event` is held.
#[must_use]
pub const fn holding(event: &WlanEvent<'_>) -> Holding {
    match event {
        WlanEvent::Signal { .. } => Holding::Standing(Standing::Signal),
        WlanEvent::RadioChanged { .. } => Holding::Standing(Standing::Radio),
        WlanEvent::ScanDone { .. } => Holding::Standing(Standing::ScanDone),
        WlanEvent::AuthRx { .. } | WlanEvent::EapolRx { .. } => Holding::Frame,
        WlanEvent::AuthStart { .. }
        | WlanEvent::Associated { .. }
        | WlanEvent::JoinFailed { .. }
        | WlanEvent::PortAuthorized { .. }
        | WlanEvent::Disassociated { .. }
        | WlanEvent::DeviceFault { .. } => Holding::Outcome,
    }
}

/// Events held in order, at most a bound of them.
#[derive(Debug)]
pub struct Backlog<T> {
    held: VecDeque<(Holding, T)>,
    bound: usize,
    lost: u64,
}

impl<T> Backlog<T> {
    /// An empty backlog holding at most `bound` events.
    #[must_use]
    pub const fn new(bound: usize) -> Self {
        Self {
            held: VecDeque::new(),
            bound,
            lost: 0,
        }
    }

    /// Hold `event`, held as `holding`, behind what is already held.
    pub fn push(&mut self, holding: Holding, event: T) {
        if matches!(holding, Holding::Standing(_)) {
            self.held.retain(|(held, _)| *held != holding);
        }
        if self.held.len() >= self.bound {
            let first =
                |wanted: fn(&Holding) -> bool| self.held.iter().position(|(held, _)| wanted(held));
            let victim = first(|held| *held == Holding::Frame)
                .or_else(|| first(|held| matches!(held, Holding::Standing(_))))
                .unwrap_or(0);
            if self.held.remove(victim).is_some() {
                self.lost = self.lost.saturating_add(1);
            }
        }
        self.held.push_back((holding, event));
    }

    /// The oldest event held.
    #[must_use]
    pub fn front(&self) -> Option<&T> {
        self.held.front().map(|(_, event)| event)
    }

    /// Take the oldest event held.
    pub fn pop_front(&mut self) -> Option<T> {
        self.held.pop_front().map(|(_, event)| event)
    }

    /// Whether nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Forget everything held.
    pub fn clear(&mut self) {
        self.held.clear();
    }

    /// How many events were given up since this was last asked.
    pub fn take_lost(&mut self) -> u64 {
        core::mem::take(&mut self.lost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCAN: Holding = Holding::Standing(Standing::ScanDone);

    #[test]
    fn a_standing_event_replaces_its_own_kind_at_the_back() {
        let mut backlog = Backlog::new(8);
        backlog.push(SCAN, 1);
        backlog.push(Holding::Outcome, 2);
        backlog.push(SCAN, 3);
        assert_eq!(backlog.pop_front(), Some(2));
        assert_eq!(backlog.pop_front(), Some(3));
        assert!(backlog.is_empty());
        assert_eq!(backlog.take_lost(), 0, "a replacement is no loss");
    }

    /// Regression: past the bound the oldest event went whatever it was, an
    /// outcome nothing tells again among them.
    #[test]
    fn past_the_bound_a_frame_goes_before_a_standing_event_and_an_outcome_last() {
        let mut backlog = Backlog::new(3);
        backlog.push(Holding::Outcome, 1);
        backlog.push(SCAN, 2);
        backlog.push(Holding::Frame, 3);
        backlog.push(Holding::Outcome, 4);
        backlog.push(Holding::Outcome, 5);
        backlog.push(Holding::Outcome, 6);
        let held: alloc::vec::Vec<u32> = core::iter::from_fn(|| backlog.pop_front()).collect();
        assert_eq!(
            held,
            [4, 5, 6],
            "the frame, the scan's end, then the oldest outcome"
        );
        assert_eq!(backlog.take_lost(), 3);
        assert_eq!(backlog.take_lost(), 0);
    }
}
