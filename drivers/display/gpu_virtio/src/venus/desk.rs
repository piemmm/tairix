//! The desk between the GPU's threads and the display loop, which alone keeps
//! the device: the GPU's threads queue orders, the display loop carries them
//! out on its own turn and hands each answer back with what its sender left
//! with the order, so the display path waits for no GPU request.
//!
//! An order keeps one place at the desk ([`Place`]) from its queueing until
//! its answer is acted on, so the display loop has no memory to make for it, and
//! none is made while the desk is locked. What makes something leaves its place
//! to what lets that go, so no want of memory strands it on the host.
//! The loop is roused once per burst of orders: a rouse the kernel could not
//! deliver is owed, and given again by the thread that waits for answers.
//!
//! Orders are carried out as they came, but that one unmap alone is with the
//! device at a time and what comes behind it passes those waiting
//! ([`Unmaps`]): the display's commands would otherwise wait behind all that a
//! program letting much go has asked, where they wait for one of them at most.

use alloc::boxed::Box;

use tairix_abi::ipc::{SendRefusal, IPC_MEMORY_RETRY_NS};
use tairix_abi::{DriverError, Duration64};
use tairix_inline::ArrayVec;
use tairix_rt::sync::{Condvar, Mutex, MutexGuard};
use tairix_virtio::Part;

use super::places::{Place, Queue};
use super::region::Mapped;
use super::unmaps::Unmaps;
use crate::three_d::{Blob, Context};
use crate::wire::BlobSpec;

/// The longest command stream an order carries in itself: the few commands
/// that point the renderer at the context's shared streams.
pub(crate) const PAYLOAD_MAX: usize = 128;

/// The commands of a [`Order::Submit`].
pub(crate) type Payload = ArrayVec<u8, PAYLOAD_MAX>;

/// What the GPU's threads ask of the device.
pub(crate) enum Order {
    MakeContext,
    MakeBlob(Context, BlobSpec),
    /// Map the blob at the part's place in the host-visible region, then the
    /// part into the driver.
    MapBlob(Blob, Part),
    /// Run `payload` in the context, fenced on its ring `ring`.
    Submit {
        context: Context,
        ring: u8,
        payload: Payload,
    },
}

/// What the GPU's threads have the device let go.
pub(crate) enum End {
    Context(Context),
    Blob(Blob),
    /// Unmap the part from the driver, then the blob from the region: the
    /// blob's own end comes next, once its part has come back.
    Mapping(Mapped),
}

/// What the display loop carries out.
pub(crate) enum Work {
    Order(Order),
    End(End),
}

/// What the device did of an order.
pub(crate) enum Answer {
    Done,
    Context(Context),
    Blob(Blob),
    /// The part, its blob mapped there by the device; its window where the
    /// driver could map it too.
    Mapped(Part),
    /// The part, out of the driver and the region, free to be released.
    Unmapped(Part),
    /// Refused, with the part the order lent where the device maps nothing
    /// into it.
    Refused(DriverError, Option<Part>),
}

/// What rouses the display loop.
pub(crate) trait Rouse: Send + Sync {
    /// Rouse it, answering whether a rouse is now on its way.
    fn rouse(&self) -> bool;
}

/// Rouses the display loop with a message on the port it parks on.
pub(crate) struct PortRouse(pub(crate) u64);

impl Rouse for PortRouse {
    fn rouse(&self) -> bool {
        match tairix_rt::ipc_send(self.0, &[1]) {
            Ok(()) => true,
            // A full lane already holds a rouse on its way.
            Err(errno) => SendRefusal::of(errno) == SendRefusal::Full,
        }
    }
}

/// Where the display loop's next rouse stands.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Rousing {
    /// None is on its way.
    Idle,
    /// One is, not yet spent.
    Coming,
    /// One could not be given: the answering thread gives it again.
    Owed,
}

/// An answer being acted on.
struct Acted<T> {
    then: T,
    answer: Answer,
    /// Its order's place, where nothing is left to let go in it.
    spent: Option<Box<Place<T>>>,
}

struct State<T> {
    /// What waits for the display loop, the unmaps aside but for one put back.
    orders: Queue<T>,
    unmaps: Unmaps<T>,
    /// What the display loop has taken and not answered.
    taken: Queue<T>,
    /// What is answered, its answer not yet acted on.
    answered: Queue<T>,
    /// The places left to what lets go what was made, one for each thing not
    /// yet being let go.
    kept: Queue<T>,
    next_tag: u64,
    rousing: Rousing,
    /// The answering thread waits to be told of an answer.
    answer_awaited: bool,
    closed: bool,
    /// No memory is to be had for a place.
    #[cfg(test)]
    starved: bool,
}

impl<T> State<T> {
    /// Queue `work` in `place`.
    fn queue(&mut self, mut place: Box<Place<T>>, work: Work, then: T) {
        let whose = match &work {
            Work::End(End::Mapping(mapped)) => Some(mapped.context),
            _ => None,
        };
        place.fill(self.next_tag, work, then);
        self.next_tag += 1;
        match whose {
            Some(context) => self.unmaps.push(place, context),
            None => self.orders.push_back(place),
        }
    }

    /// The next to be carried out, and its tag: as they came, but for an unmap
    /// waiting for the one before it.
    fn take(&mut self) -> Option<(u64, Work)> {
        let order = self.orders.front().map(|place| place.tag);
        let unmap = self.unmaps.next().map(|place| place.tag);
        let unmaps = unmap.is_some_and(|unmap| order.is_none_or(|order| unmap < order));
        let mut place = if unmaps {
            self.unmaps.take()
        } else {
            self.orders.pop_front()
        }?;
        let work = place.take()?;
        let tag = place.tag;
        self.taken.push_back(place);
        Some((tag, work))
    }

    /// The next answer to act on, its order's place kept for what lets go what
    /// the answer leaves.
    fn act(&mut self) -> Option<Acted<T>> {
        let mut place = self.answered.pop_front()?;
        let (then, answer) = place.answered()?;
        self.unmaps.answered(place.tag);
        let leaves = match &answer {
            Answer::Context(_) | Answer::Blob(_) | Answer::Unmapped(_) => true,
            // A blob whose part came back is ended next; one still mapped never is.
            Answer::Refused(_, part) => place.unmaps && part.is_some(),
            Answer::Done | Answer::Mapped(_) => false,
        };
        let spent = if leaves {
            self.kept.push_back(place);
            None
        } else {
            Some(place)
        };
        Some(Acted {
            then,
            answer,
            spent,
        })
    }

    /// Whether no order is left to answer.
    fn is_idle(&self) -> bool {
        self.orders.is_empty() && self.taken.is_empty() && self.unmaps.is_empty()
    }

    /// Whether the answering thread must rouse the display loop: for a rouse
    /// that could not be given, or for an unmap whose turn came as the one
    /// before it was acted on.
    fn must_rouse(&self) -> bool {
        match self.rousing {
            Rousing::Owed => true,
            Rousing::Idle => self.unmaps.next().is_some(),
            Rousing::Coming => false,
        }
    }
}

/// The desk, each order carrying back a `T` its sender left with it.
pub(crate) struct Desk<T> {
    state: Mutex<State<T>>,
    answered: Condvar,
    rouse: Box<dyn Rouse>,
}

impl<T: Send> Desk<T> {
    pub(crate) fn new(rouse: Box<dyn Rouse>) -> Self {
        Self {
            state: Mutex::new(State {
                orders: Queue::new(),
                unmaps: Unmaps::new(),
                taken: Queue::new(),
                answered: Queue::new(),
                kept: Queue::new(),
                next_tag: 1,
                rousing: Rousing::Idle,
                answer_awaited: false,
                closed: false,
                #[cfg(test)]
                starved: false,
            }),
            answered: Condvar::new(),
            rouse,
        }
    }

    /// The bytes the desk keeps for letting one thing made go.
    pub(crate) const fn kept_bytes() -> u64 {
        size_of::<Place<T>>() as u64
    }

    /// Queue `order`, its answer handed back with `then`.
    ///
    /// # Errors
    ///
    /// The order and `then` again, where there is no memory for it.
    #[allow(
        clippy::result_large_err,
        reason = "a refused order goes back whole, so its sender keeps the part it lent"
    )]
    pub(crate) fn order(&self, order: Order, then: T) -> Result<(), (Order, T)> {
        let place = Place::try_new();
        let state = self.state.lock();
        #[cfg(test)]
        let place = place.filter(|_| !state.starved);
        let Some(place) = place else {
            return Err((order, then));
        };
        self.queue(state, place, Work::Order(order), then);
        Ok(())
    }

    /// Queue `end`, its answer handed back with `then`, in the place kept for
    /// it since what it lets go was made.
    pub(crate) fn end(&self, end: End, then: T) {
        let mut state = self.state.lock();
        let place = state.kept.pop_front();
        debug_assert!(place.is_some(), "what was made is let go once");
        if let Some(place) = place {
            self.queue(state, place, Work::End(end), then);
        }
    }

    /// Queue `work` in `place`, rousing the display loop where nothing else
    /// will.
    fn queue(
        &self,
        mut state: MutexGuard<'_, State<T>>,
        place: Box<Place<T>>,
        work: Work,
        then: T,
    ) {
        // An unmap's turn comes as the one given is acted on.
        let waits = matches!(work, Work::End(End::Mapping(_))) && state.unmaps.is_out();
        state.queue(place, work, then);
        let rouse = !waits && state.rousing != Rousing::Coming;
        if rouse {
            state.rousing = Rousing::Coming;
        }
        drop(state);
        if rouse && !self.rouse.rouse() {
            self.state.lock().rousing = Rousing::Owed;
            self.answered.notify_all();
        }
    }

    /// The display loop's turn begins: a rouse arriving from here on is for
    /// orders this turn may not see.
    pub(crate) fn begin_turn(&self) {
        self.state.lock().rousing = Rousing::Idle;
    }

    /// The next to be carried out, and the tag its answer is given under.
    pub(crate) fn take(&self) -> Option<(u64, Work)> {
        self.state.lock().take()
    }

    /// Put back `work`, taken under `tag`, which the device has no room for
    /// yet: first in line.
    pub(crate) fn put_back(&self, tag: u64, work: Work) {
        let mut state = self.state.lock();
        let Some(mut place) = state.taken.remove(tag) else {
            return;
        };
        place.put_back(work);
        state.orders.push_front(place);
    }

    /// Answer what was taken under `tag`.
    pub(crate) fn answer(&self, tag: u64, answer: Answer) {
        let mut state = self.state.lock();
        let Some(mut place) = state.taken.remove(tag) else {
            return;
        };
        place.answer(answer);
        state.answered.push_back(place);
        let awaited = core::mem::take(&mut state.answer_awaited);
        drop(state);
        if awaited {
            self.answered.notify_all();
        }
    }

    /// Wait for the next answer and what its sender left with it, giving any
    /// owed rouse again meanwhile; `None` once the desk is closed and every
    /// order answered.
    pub(crate) fn next_answer(&self) -> Option<(T, Answer)> {
        let mut state = self.state.lock();
        loop {
            if state.must_rouse() {
                state.rousing = Rousing::Coming;
                drop(state);
                let roused = self.rouse.rouse();
                state = self.state.lock();
                if !roused {
                    state.rousing = Rousing::Owed;
                }
            }
            if let Some(acted) = state.act() {
                // Without the lock, which the display loop waits for.
                drop(state);
                drop(acted.spent);
                return Some((acted.then, acted.answer));
            }
            if state.closed && state.is_idle() {
                return None;
            }
            state.answer_awaited = true;
            state = if state.rousing == Rousing::Owed {
                let retry = Duration64::from_nanos(IPC_MEMORY_RETRY_NS);
                self.answered.wait_timeout(state, retry).0
            } else {
                self.answered.wait(state)
            };
        }
    }

    /// Take no more orders; the answering thread ends once every order is
    /// answered.
    #[cfg(test)]
    pub(crate) fn close(&self) {
        self.state.lock().closed = true;
        self.answered.notify_all();
    }

    /// How many places are kept for letting go what was made.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        self.state.lock().kept.iter().count()
    }

    /// Have no memory for another place from here on.
    #[cfg(test)]
    pub(crate) fn starve(&self) {
        self.state.lock().starved = true;
    }

    /// Whether an answer waits for the answering thread.
    #[cfg(test)]
    pub(crate) fn has_answers(&self) -> bool {
        !self.state.lock().answered.is_empty()
    }
}

#[cfg(test)]
#[path = "desk_tests.rs"]
pub(super) mod tests;
