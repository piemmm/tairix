//! What the wireless service is owed: the events its port has not taken yet,
//! posted in order and held while a wait stands between them and the port,
//! by the rule of [`crate::backlog`].

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{WlanEvent, WLAN_EVENT_MAX};
use tairix_abi::ipc::{MemoryPause, SendWait, Sent};
use tairix_abi::Errno;
use tairix_log::Doubling;

use crate::backlog::{holding, Backlog};

/// Events held at most.
pub const EVENTS_HELD: usize = 32;

/// What posting came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Flushed {
    /// Everything held went, or the oldest waits on room or memory.
    Settled,
    /// The port is gone, and the service with it.
    PortGone,
}

/// The events held for the service's port, and what the oldest waits on.
#[derive(Debug)]
pub struct Owed {
    held: Backlog<Vec<u8>>,
    wait: Option<SendWait>,
    pause: MemoryPause,
    lost: Doubling,
}

impl Default for Owed {
    fn default() -> Self {
        Self {
            held: Backlog::new(EVENTS_HELD),
            wait: None,
            pause: MemoryPause::default(),
            lost: Doubling::new(),
        }
    }
}

impl Owed {
    /// Hold `event` behind what is already held.
    pub fn push(&mut self, event: &WlanEvent<'_>) {
        let mut frame = [0u8; WLAN_EVENT_MAX];
        // WLAN_EVENT_MAX holds the largest event.
        let Ok(len) = event.encode(&mut frame) else {
            return;
        };
        self.held.push(holding(event), frame[..len].to_vec());
        self.lost.add(self.held.take_lost());
    }

    /// Count `lost` events given up before they reached this queue.
    pub fn count_lost(&mut self, lost: u64) {
        self.lost.add(lost);
    }

    /// Post what is held to `port` through `send`, oldest first, until all
    /// of it is taken or a refusal a wait lifts holds the rest. An event
    /// refused for good is given up and counted. Nothing goes while a wait
    /// stands: the room wake or the memory retry ends it.
    pub fn flush<F>(&mut self, port: u64, mut send: F) -> Flushed
    where
        F: FnMut(u64, &[u8]) -> Result<(), Errno>,
    {
        if self.wait.is_some() {
            return Flushed::Settled;
        }
        while let Some(frame) = self.held.front() {
            match Sent::of(send(port, frame)) {
                Sent::Taken => {
                    self.held.pop_front();
                }
                Sent::Refused(_) => {
                    self.held.pop_front();
                    self.lost.note();
                }
                Sent::Waits(wait) => {
                    self.wait = Some(wait);
                    return Flushed::Settled;
                }
                Sent::Gone => return Flushed::PortGone,
            }
        }
        Flushed::Settled
    }

    /// Room at the port: post what waited for it.
    pub fn retry_room<F>(&mut self, port: u64, send: F) -> Flushed
    where
        F: FnMut(u64, &[u8]) -> Result<(), Errno>,
    {
        if !self.wants_room() {
            return Flushed::Settled;
        }
        self.wait = None;
        self.flush(port, send)
    }

    /// The memory retry at `now_ns`: once the pause begun for an event the
    /// kernel had no memory for has run, post again.
    pub fn retry_starved<F>(&mut self, now_ns: u64, port: u64, send: F) -> Flushed
    where
        F: FnMut(u64, &[u8]) -> Result<(), Errno>,
    {
        if !self.pause.ran_out(|| now_ns) || !self.starved() {
            return Flushed::Settled;
        }
        self.wait = None;
        self.flush(port, send)
    }

    /// How long until the next memory retry falls due, beginning its pause at
    /// `now_ns` where none runs, while the oldest event waits on memory.
    pub fn next_retry(&mut self, now_ns: u64) -> Option<u64> {
        self.pause.keep(self.starved(), || now_ns);
        self.pause.ends().map(|at| at.saturating_sub(now_ns))
    }

    /// The room member could not be armed: what waits for room waits on the
    /// timed retry instead, which nothing else would then lift.
    pub fn watch_refused(&mut self) {
        if self.wants_room() {
            self.wait = Some(SendWait::Memory);
        }
    }

    /// Whether the oldest event waits on kernel memory.
    #[must_use]
    pub fn starved(&self) -> bool {
        self.wait == Some(SendWait::Memory)
    }

    /// Whether the oldest event waits for room at the port. Room is
    /// level-triggered, so a member armed with nothing waiting would wake the
    /// loop for ever.
    #[must_use]
    pub fn wants_room(&self) -> bool {
        self.wait == Some(SendWait::Room)
    }

    /// Forget everything held: the port's owner detached or is gone.
    pub fn clear(&mut self) {
        self.held.clear();
        self.wait = None;
        self.pause.stop();
    }

    /// How many events were given up — past the bound or refused for good —
    /// once the count has doubled since it was last taken.
    pub fn lost_to_report(&mut self) -> Option<u64> {
        self.lost.take_due()
    }
}

#[cfg(test)]
#[path = "owed_tests.rs"]
mod tests;
