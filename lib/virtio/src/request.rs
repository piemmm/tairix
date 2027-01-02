//! One request at a time on a split virtqueue.

use crate::host::{CompletionSignal, VirtioHost};
use crate::queue::{ChainSegment, SplitQueue, UsedToken};
use crate::transport::{Transport, VirtioError};
use tairix_abi::DriverError;

/// Most wakes of the device's own in a row that bring no completion a request
/// tolerates before failing closed.
///
/// A healthy device posts its completions within a wake or two of the notify:
/// an early wake whose used-ring write is not yet visible, or a wake for
/// another of its queues, costs one re-read. A count far above that turns a
/// device raising its interrupt without end into a deterministic fault well
/// before the request's deadline would. A wake the device did not raise, for
/// another on its line, is not its storm and is bounded by the budget alone.
pub const MAX_COMPLETION_WAKES: u32 = 1024;

/// A split virtqueue that carries one request at a time.
///
/// A request the device leaves unanswered is failed to its caller, but its
/// chain — and every buffer the chain names — stays the device's until the
/// device hands it back. Until [`Self::settle`] sees it come back no later
/// request is published, so a late completion is never taken for a later
/// request's, and no request reuses memory the device may still be using.
pub struct RequestQueue {
    queue: SplitQueue,
    abandoned: Option<Abandoned>,
}

/// A published request whose completion was not seen.
#[derive(Clone, Copy)]
struct Abandoned {
    /// When the device was last notified of it, on the host's clock.
    notified_ns: u64,
    /// The budget it was given, and so how often the device is reminded of it.
    budget_ns: u64,
}

impl RequestQueue {
    /// Carry requests on `queue`, which holds no chain yet.
    #[must_use]
    pub fn new(queue: SplitQueue) -> Self {
        Self {
            queue,
            abandoned: None,
        }
    }

    /// Whether a chain an earlier request abandoned is still with the device.
    #[must_use]
    pub fn is_abandoned(&self) -> bool {
        self.abandoned.is_some()
    }

    /// Look for the completion of a request an earlier call abandoned.
    ///
    /// Returns it when its chain has just come back, after which the buffers
    /// it named are the driver's again, and `None` when no chain was out. While
    /// it is still out the device is notified again, in case the first notify
    /// was the one it missed — at most once per the abandoned request's budget
    /// on `host`'s clock, however often this is called.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceOffline`] while the chain is still with the device,
    /// or the mapped queue error for a completion the device had no right to
    /// post.
    pub fn settle<T: Transport>(
        &mut self,
        transport: &mut T,
        host: &dyn VirtioHost,
    ) -> Result<Option<UsedToken>, DriverError> {
        let Some(abandoned) = self.abandoned.as_mut() else {
            return Ok(None);
        };
        match self.queue.poll_used() {
            // The queue answers only for chains it holds, and holds this alone.
            Ok(token) => {
                transport.ack_interrupt();
                self.abandoned = None;
                Ok(Some(token))
            }
            Err(VirtioError::NoCompletion) => {
                let now_ns = host.now_ns();
                if now_ns.saturating_sub(abandoned.notified_ns) >= abandoned.budget_ns {
                    abandoned.notified_ns = now_ns;
                    self.queue.kick(transport);
                }
                Err(DriverError::DeviceOffline)
            }
            Err(err) => Err(err.as_driver_error()),
        }
    }

    /// Publish `segments`, notify the device, and wait for that chain's own
    /// completion, for at most `budget_ns` in all.
    ///
    /// A wake is only advisory — the used-ring write and the interrupt can be
    /// observed in either order, and a shared line can wake the wait for
    /// another queue — so the ring is read after every wake, and each wait is
    /// given only what is left of the budget. A wait that times out, or could
    /// not be made at all, ends the request once the ring has been read again.
    /// [`MAX_COMPLETION_WAKES`] ends a storm of wakes sooner. Nothing is
    /// published while the ring holds a completion: with no chain out, it
    /// answers nothing. The device's interrupt is acknowledged whatever the
    /// outcome, so its line is clear before the next request re-arms it.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceOffline`] while an earlier request is still out, or
    /// once a wait times out, or the budget is spent, with the chain not yet
    /// back; [`DriverError::DeviceFault`] for an empty chain or one longer than
    /// the queue, a completion posted with nothing out, or a wake storm; the mapped
    /// queue error for a completion the device had no right to post. Every
    /// failure after the request was published leaves its chain abandoned.
    pub fn submit_and_wait<T: Transport>(
        &mut self,
        transport: &mut T,
        host: &dyn VirtioHost,
        segments: &[ChainSegment],
        budget_ns: u64,
    ) -> Result<UsedToken, DriverError> {
        if self.abandoned.is_some() {
            return Err(DriverError::DeviceOffline);
        }
        if self.queue.poll_used() != Err(VirtioError::NoCompletion) {
            return Err(DriverError::DeviceFault);
        }
        let notified_ns = host.now_ns();
        self.queue
            .add_chain(segments)
            .map_err(VirtioError::as_driver_error)?;
        self.queue.kick(transport);
        let completed = await_completions(
            &mut self.queue,
            (transport, host),
            (budget_ns, notified_ns.saturating_add(budget_ns)),
            |_| Ok(true),
        );
        if completed.is_err() {
            self.abandoned = Some(Abandoned {
                notified_ns,
                budget_ns,
            });
        }
        transport.ack_interrupt();
        completed
    }

    /// Never return the rings to their pool: the device may still be using
    /// them.
    pub fn withhold(&mut self) {
        self.queue.withhold();
    }
}

/// Hand each completion `queue` posts to `take`, waiting on `host` for more,
/// until `take` says the wait is over, answering the completion that ended
/// it; for at most `budget_ns`, which runs out at `deadline_ns`.
///
/// A wake is only advisory, so the ring is drained after every one and each
/// wait is given only what is left of the budget. A wait that times out, or
/// could not be made at all, ends it once the ring has been read again, and
/// [`MAX_COMPLETION_WAKES`] in a row of the device's own that bring nothing end
/// it sooner. A wake that leaves a chain out has the device's interrupt
/// acknowledged before the next wait, which a wired line still raised would
/// end at once; one that ends the wait is the caller's to acknowledge.
///
/// # Errors
///
/// [`DriverError::DeviceOffline`] once the budget is spent,
/// [`DriverError::DeviceFault`] for a wake storm, the mapped queue error for
/// a completion the device had no right to post, or `take`'s own refusal.
pub(crate) fn await_completions<T: Transport>(
    queue: &mut SplitQueue,
    (transport, host): (&mut T, &dyn VirtioHost),
    (budget_ns, deadline_ns): (u64, u64),
    mut take: impl FnMut(UsedToken) -> Result<bool, DriverError>,
) -> Result<UsedToken, DriverError> {
    let index = queue.index();
    let mut left = budget_ns;
    let mut idle_wakes = 0;
    let mut drain = |idle_wakes: &mut u32| loop {
        match queue.poll_used() {
            Ok(token) => {
                if take(token)? {
                    return Ok(Some(token));
                }
                *idle_wakes = 0;
            }
            Err(VirtioError::NoCompletion) => return Ok(None),
            Err(err) => return Err(err.as_driver_error()),
        }
    };
    loop {
        // Read again after an acknowledgement too: what was posted before it
        // raises the line no more.
        if let Some(last) = drain(&mut idle_wakes)? {
            return Ok(last);
        }
        if left == 0 {
            return Err(DriverError::DeviceOffline);
        }
        if idle_wakes == MAX_COMPLETION_WAKES {
            return Err(DriverError::DeviceFault);
        }
        match host.notify_wait(index, left) {
            CompletionSignal::Fired => {
                if let Some(last) = drain(&mut idle_wakes)? {
                    return Ok(last);
                }
                idle_wakes += u32::from(transport.ack_interrupt());
                // Read only after a wake that left a chain out, so a request
                // answered on its first wake costs one clock reading.
                left = deadline_ns.saturating_sub(host.now_ns());
            }
            // The ring is read once more, where a completion whose interrupt
            // was lost already is.
            CompletionSignal::TimedOut => left = 0,
        }
    }
}
