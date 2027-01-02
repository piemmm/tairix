//! A GPU for an application's windows to be drawn by: the first of those drivers serve that
//! what draws them can be made on.

use alloc::string::String;
#[cfg(freestanding)]
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

#[cfg(freestanding)]
use tairix_abi::gpu::GpuDeviceDescriptor;
use tairix_abi::Errno;
use tairix_gpu::Error;
#[cfg(freestanding)]
use tairix_gpu::{Context, ContextDesc, Device};
use tairix_procinfo::ListError;
#[cfg(freestanding)]
use tairix_procinfo::{gpus_served, IpcTransport};
use tairix_util::fallible;

/// Why nothing could be made on a GPU.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unmade {
    /// Its driver would not take a client.
    Driver(Errno),
    /// It was refused what was to be made.
    Device(Error),
}

impl fmt::Display for Unmade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Driver(errno) => write!(f, "its driver would not answer ({errno})"),
            Self::Device(error) => write!(f, "{error}"),
        }
    }
}

impl From<Error> for Unmade {
    fn from(error: Error) -> Self {
        Self::Device(error)
    }
}

/// Why the GPUs drivers serve could not be listed.
#[derive(Debug)]
pub struct Unlisted(ListError);

impl fmt::Display for Unlisted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let why = self.0.errno();
        write!(f, "the served GPUs could not be listed ({why})")
    }
}

/// What was made on a GPU, and what it was made by: let go in that order.
#[cfg(freestanding)]
#[derive(Debug)]
pub struct Found<T> {
    /// The GPU's hardware node.
    pub node: u32,
    /// What was made on it.
    pub made: T,
    /// The context it was made in.
    pub context: Arc<Context>,
    /// The GPU.
    pub device: Device,
}

/// What `make` makes on `gpu`, its driver reached through a region `at_once` bytes cross in
/// at once ([`Device::connect`]).
///
/// # Errors
///
/// The driver's refusal of a client or of its context, and `make`'s own.
#[cfg(freestanding)]
pub fn on_gpu<T>(
    gpu: &GpuDeviceDescriptor,
    at_once: usize,
    make: impl FnOnce((&Device, &Arc<Context>)) -> Result<T, Error>,
) -> Result<Found<T>, Unmade> {
    let device = Device::connect(gpu.endpoint, at_once).map_err(Unmade::Driver)?;
    let context = Arc::new(device.create_context(&ContextDesc::default())?);
    Ok(Found {
        node: gpu.node,
        made: make((&device, &context))?,
        context,
        device,
    })
}

/// The GPUs found not to draw an application's windows, and why each would not.
#[derive(Debug, Default)]
pub struct Wanting {
    nodes: Vec<u32>,
    why: String,
}

impl Wanting {
    /// The GPU of hardware node `node` will not do, for `why`: `first_gpu` passes it
    /// over. Whether there was memory to remember it in.
    #[must_use]
    pub fn add(&mut self, node: u32, why: impl fmt::Display) -> bool {
        let after = if self.why.is_empty() { "" } else { "; " };
        let told = fallible::written(|out| {
            write!(out, "{}{after}gpu {node} cannot draw it: {why}", self.why)
        });
        let Some(told) = told.filter(|_| self.nodes.try_reserve(1).is_ok()) else {
            return false;
        };
        self.why = told;
        self.nodes.push(node);
        true
    }

    /// Why each would not, as it may be told to whoever started the application: `None`
    /// where none was found so.
    #[must_use]
    pub fn why(&self) -> Option<&str> {
        (!self.why.is_empty()).then_some(self.why.as_str())
    }
}

/// The first of the GPUs drivers serve that `make` can be made on, as [`on_gpu`], but for
/// those `wanting`, which each that it cannot be made on joins: none where there is no
/// other.
///
/// # Errors
///
/// Why the GPUs served could not be listed.
#[cfg(freestanding)]
pub fn first_gpu<T>(
    at_once: usize,
    wanting: &mut Wanting,
    mut make: impl FnMut((&Device, &Arc<Context>)) -> Result<T, Error>,
) -> Result<Option<Found<T>>, Unlisted> {
    let served = gpus_served(&IpcTransport).map_err(Unlisted)?;
    for gpu in &served {
        if wanting.nodes.contains(&gpu.node) {
            continue;
        }
        match on_gpu(gpu, at_once, &mut make) {
            Ok(found) => return Ok(Some(found)),
            // One forgotten would only be tried again.
            Err(why) => drop(wanting.add(gpu.node, why)),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;

    /// Each GPU found wanting is told of with the rest, and none is where none was.
    #[test]
    fn every_gpu_that_would_not_do_is_told_of_once() {
        let mut wanting = Wanting::default();
        assert_eq!(wanting.why(), None);
        assert!(wanting.add(7, Error::TooLarge));
        let first = format!("gpu 7 cannot draw it: {}", Error::TooLarge);
        assert_eq!(wanting.why(), Some(first.as_str()));
        assert!(wanting.add(9, Unmade::Driver(Errno::Busy)));
        let both = format!(
            "{first}; gpu 9 cannot draw it: {}",
            Unmade::Driver(Errno::Busy)
        );
        assert_eq!(wanting.why(), Some(both.as_str()));
        assert_eq!(wanting.nodes, [7, 9]);
    }
}
