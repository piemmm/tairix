//! The device's host-visible region, as the driver's threads share it: blobs
//! are placed in its parts, and a part is free for another once the device has
//! unmapped its blob, in its own time.

use alloc::sync::Arc;
use core::num::NonZeroU64;

use tairix_abi::driver::{MemoryMapper, MemoryWindow, RegionCaching};
use tairix_abi::DriverError;
use tairix_rt::sync::{Condvar, Mutex, MutexGuard};
use tairix_virtio::{Part, SharedMemory, VirtioError};

use super::departures::{tell, wait, Departed, Departures};
use crate::three_d::{Blob, Context};

/// A blob of host memory of a context's, and the part of the region it is
/// mapped at.
pub(crate) struct Mapped {
    pub(crate) context: Context,
    pub(crate) blob: Blob,
    pub(crate) part: Part,
}

impl Mapped {
    /// The driver's window on it.
    pub(crate) fn window(&self) -> Result<&MemoryWindow, DriverError> {
        self.part.window().ok_or(DriverError::DeviceFault)
    }
}

/// The region, and the parts of it on their way back.
pub(crate) struct Region {
    parts: Mutex<Parts>,
    /// Told as a part comes back, or is known never to.
    settled: Condvar,
}

struct Parts {
    memory: SharedMemory,
    /// Those on their way back.
    departures: Departures,
    /// The least that any thread waiting for room wants.
    least: u64,
}

impl Parts {
    /// A thread waits for `len` bytes of room.
    fn want(&mut self, len: u64) {
        self.least = self.least.min(len);
    }

    /// Whether a thread that waits has room in the `run` bytes free together now,
    /// or nothing left to wait for.
    fn end_a_wait(&self, run: u64) -> bool {
        run >= self.least || self.departures.end_a_wait()
    }
}

impl Departed for Parts {
    fn departures(&mut self) -> &mut Departures {
        &mut self.departures
    }
}

impl Region {
    pub(crate) const fn new(memory: SharedMemory) -> Self {
        Self {
            parts: Mutex::new(Parts {
                memory,
                departures: Departures::new(),
                least: u64::MAX,
            }),
            settled: Condvar::new(),
        }
    }

    /// Hold a part of `len` bytes. Where there is no room, every part on its
    /// way back now is waited for before it is refused, and no other: what is
    /// let go after keeps nobody waiting for good.
    ///
    /// # Errors
    ///
    /// As [`SharedMemory::reserve`].
    pub(crate) fn reserve(&self, len: u64) -> Result<Part, VirtioError> {
        let parts = self.parts.lock();
        let until = parts.departures.next();
        self.reserve_by(parts, until, len)
    }

    /// [`Self::reserve`], refused once every part before the `until`th to start
    /// back has settled.
    fn reserve_by(
        &self,
        mut parts: MutexGuard<'_, Parts>,
        until: NonZeroU64,
        len: u64,
    ) -> Result<Part, VirtioError> {
        loop {
            match parts.memory.reserve(len) {
                Err(VirtioError::Host(DriverError::NoSpace))
                    if !parts.departures.settled_before(until) && len <= parts.memory.size() =>
                {
                    parts.want(len);
                    parts = wait(&self.settled, parts, until);
                }
                reserved => return reserved,
            }
        }
    }

    /// Map `part` into the driver, as [`SharedMemory::map`].
    pub(crate) fn map(
        &self,
        part: &mut Part,
        mapper: &dyn MemoryMapper,
        caching: RegionCaching,
    ) -> Result<(), VirtioError> {
        let parts = self.parts.lock();
        parts.memory.map(part, mapper, caching).map(|_| ())
    }

    /// Unmap `part` from the driver, as [`SharedMemory::unmap`].
    pub(crate) fn unmap(
        &self,
        part: &mut Part,
        mapper: &dyn MemoryMapper,
    ) -> Result<(), VirtioError> {
        self.parts.lock().memory.unmap(part, mapper)
    }

    /// Give back `part`, which the device maps nothing into. One the driver
    /// still maps is kept from every other for good.
    pub(crate) fn release(&self, part: Part) {
        let mut parts = self.parts.lock();
        let run = parts.memory.release(part).unwrap_or(0);
        self.tell(parts, run);
    }

    /// Have every thread that waits for room look again, where the `run` bytes
    /// free together now are enough for one of them, or one waits for nothing any
    /// more: a look goes over every part there is, and nobody else has the region
    /// meanwhile.
    fn tell(&self, mut parts: MutexGuard<'_, Parts>, run: u64) {
        if parts.end_a_wait(run) {
            parts.least = u64::MAX;
            tell(&self.settled, parts);
        }
    }

    /// A part is on its way back from here on.
    pub(crate) fn leave(self: &Arc<Self>) -> Leaving {
        Leaving {
            region: Some(Arc::clone(self)),
            number: self.parts.lock().departures.leave(),
        }
    }

    /// The part numbered `number`, where it was, came back or never will.
    fn settle(&self, number: Option<NonZeroU64>, came: Option<Part>) {
        let mut parts = self.parts.lock();
        let run = came.and_then(|part| parts.memory.release(part).ok());
        parts.departures.settle(number);
        self.tell(parts, run.unwrap_or(0));
    }

    /// How many parts are on their way back.
    #[cfg(test)]
    pub(crate) fn leaving(&self) -> usize {
        self.parts.lock().departures.unsettled()
    }

    /// Whether a thread waits for room, and has been told of none since.
    #[cfg(test)]
    pub(crate) fn is_waited_for(&self) -> bool {
        self.parts.lock().departures.are_waited_for()
    }

    /// Whether a thread holds the region.
    #[cfg(test)]
    pub(crate) fn is_held(&self) -> bool {
        self.parts.try_lock().is_none()
    }
}

/// A part on its way back. Dropped before it came, it never does.
pub(crate) struct Leaving {
    region: Option<Arc<Region>>,
    /// Which of those that ever started back it is, where it is noted.
    number: Option<NonZeroU64>,
}

impl Leaving {
    /// It came back: the device maps nothing into it.
    pub(crate) fn back(mut self, part: Part) {
        if let Some(region) = self.region.take() {
            region.settle(self.number, Some(part));
        }
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        if let Some(region) = self.region.take() {
            region.settle(self.number, None);
        }
    }
}

#[cfg(test)]
#[path = "region_tests.rs"]
mod tests;
