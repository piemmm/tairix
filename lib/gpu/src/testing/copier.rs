//! A device that does nothing but transfer, and that reads and writes its
//! clients' own memory where it lies, past every cache of the processes that
//! map it: what a client's use of [`Context::map_client`](crate::Context) is
//! held to.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::time::MonotonicClock;
use tairix_rt::sync::Mutex;

use super::{Grants, Shared as SharedBytes};
use crate::{
    BufferImageCopy, BufferViewDesc, ClientRegion, Commands, Depth, Device, Direction, Error,
    Extent3d, Features, Hardware, ImageDesc, ImageViewDesc, Job, JobCommand, Keep, LayoutBinding,
    Loss, MemoryProperties, MemoryRequirements, MemoryType, PipelineStage, QueueCapabilities,
    RenderStages, SamplerDesc, SetResource, Upkeep,
};

/// The bytes of a texel of every image it makes.
const TEXEL: usize = 4;

/// The device, of a machine of `memory` bytes, its clients' regions those
/// `grants` holds.
///
/// # Errors
///
/// A description or model that cannot be held.
pub(super) fn device(
    memory: u64,
    clock: Arc<dyn MonotonicClock + Send + Sync>,
    grants: Grants,
) -> Result<Device, Error> {
    let mut info = crate::software::info(memory)?;
    let client = MemoryType {
        heap: 0,
        properties: MemoryProperties::CLIENT,
    };
    info.memory_types
        .try_push(client)
        .map_err(|_| Error::Malformed)?;
    for family in &mut info.queue_families {
        family.capabilities = QueueCapabilities::TRANSFER;
    }
    info.features = Features::SHARED_MEMORY;
    let depths = info.engines(Depth::of(1));
    Device::hardware(Copier { grants }, info, &depths, clock).map_err(|_| Error::Malformed)
}

/// Its back end: each job run as it is started.
struct Copier {
    grants: Grants,
}

/// A context, holding what pays for it.
#[derive(Default)]
struct CopierContext {
    upkeep: Upkeep,
}

/// A memory: bytes of the device's own, or a client's, reached as a device
/// reaches them.
struct CopierMemory {
    bytes: Lies,
    upkeep: Upkeep,
}

enum Lies {
    Here(Mutex<Vec<u8>>),
    There(SharedBytes),
}

impl fmt::Debug for CopierMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CopierMemory").finish_non_exhaustive()
    }
}

impl CopierMemory {
    fn of(bytes: Lies) -> Self {
        Self {
            bytes,
            upkeep: Upkeep::default(),
        }
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let at = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        match &self.bytes {
            Lies::Here(bytes) => {
                let bytes = bytes.lock();
                let from = at.checked_add(out.len()).and_then(|end| bytes.get(at..end));
                out.copy_from_slice(from.ok_or(Error::OutOfRange)?);
                Ok(())
            }
            Lies::There(region) => region.device_read(at, out),
        }
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), Error> {
        let at = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        match &self.bytes {
            Lies::Here(bytes) => {
                let mut bytes = bytes.lock();
                let end = at.checked_add(data.len()).ok_or(Error::OutOfRange)?;
                bytes
                    .get_mut(at..end)
                    .ok_or(Error::OutOfRange)?
                    .copy_from_slice(data);
                Ok(())
            }
            Lies::There(region) => region.device_write(at, data),
        }
    }
}

/// An image, its texels in rows of its own wherever it is placed.
struct CopierImage {
    extent: Extent3d,
    texels: Mutex<Vec<u8>>,
}

impl fmt::Debug for CopierImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CopierImage")
            .field("extent", &self.extent)
            .finish_non_exhaustive()
    }
}

impl CopierImage {
    /// Move each row of `region` between the image and the buffer at `offset`
    /// into `memory`.
    fn copy(
        &self,
        (memory, offset): (&CopierMemory, u64),
        region: &BufferImageCopy,
        direction: Direction,
    ) -> Result<(), Error> {
        let index = |n: u32| usize::try_from(n).map_err(|_| Error::OutOfRange);
        let row = index(region.extent.width)? * TEXEL;
        let stride = index(self.extent.width)? * TEXEL;
        let left = index(region.origin.x)? * TEXEL;
        let mut texels = self.texels.lock();
        for y in 0..region.extent.height {
            let at = index(region.origin.y + y)? * stride + left;
            let there =
                offset + region.buffer_offset + u64::from(y) * u64::from(region.bytes_per_row);
            let texels = texels.get_mut(at..at + row).ok_or(Error::OutOfRange)?;
            match direction {
                Direction::ToImage => memory.read(there, texels)?,
                Direction::ToBuffer => memory.write(there, texels)?,
            }
        }
        Ok(())
    }
}

/// Carry `command` out.
fn execute(command: &JobCommand<'_, Copier>) -> Result<(), Error> {
    match *command {
        JobCommand::Copy { src, dst, spans } => spans.iter().try_for_each(|span| {
            let len = usize::try_from(span.len).map_err(|_| Error::OutOfRange)?;
            let mut bytes = alloc::vec![0; len];
            src.read(span.src, &mut bytes)?;
            dst.write(span.dst, &bytes)
        }),
        JobCommand::Fill {
            dst,
            offset,
            size,
            word,
        } => (0..size / 4).try_for_each(|nth| dst.write(offset + nth * 4, &word.to_le_bytes())),
        JobCommand::Update { dst, offset, data } => dst.write(offset, data),
        JobCommand::BufferImage {
            memory,
            offset,
            image,
            regions,
            direction,
        } => regions
            .iter()
            .try_for_each(|region| image.copy((memory, offset), region, direction)),
        _ => Err(Error::Unsupported),
    }
}

impl Hardware for Copier {
    type Context = CopierContext;
    type Memory = CopierMemory;
    type Image = CopierImage;
    type View = ();
    type BufferView = ();
    type Sampler = ();
    type Set = ();
    type Compute = ();
    type Render = ();

    fn create_context(&self, _: u64) -> Result<(CopierContext, u64), Error> {
        Ok((CopierContext::default(), 0))
    }

    fn keep(context: &mut CopierContext, upkeep: Upkeep) {
        context.upkeep = upkeep;
    }

    fn allocate(
        &self,
        _: &Arc<CopierContext>,
        _: u32,
        size: u64,
    ) -> Result<(CopierMemory, u64), Error> {
        let len = usize::try_from(size).map_err(|_| Error::TooLarge)?;
        let bytes = Lies::Here(Mutex::new(alloc::vec![0; len]));
        Ok((CopierMemory::of(bytes), 0))
    }

    fn map_client(
        &self,
        _: &Arc<CopierContext>,
        region: ClientRegion,
        size: u64,
    ) -> Result<(CopierMemory, u64), Error> {
        if !self.grants.reached() {
            return Err(Error::Unsupported);
        }
        let bytes = self.grants.region(region).ok_or(Error::Stale)?;
        if bytes.len() as u64 != size {
            return Err(Error::TooLarge);
        }
        // Whole pages of it are mapped.
        let past = size.next_multiple_of(PAGE_SIZE as u64) - size;
        Ok((CopierMemory::of(Lies::There(bytes)), past))
    }

    fn pay(memory: &mut CopierMemory, upkeep: Upkeep) {
        memory.upkeep = upkeep;
    }

    fn write(&self, memory: &CopierMemory, offset: u64, data: &[u8]) -> Result<(), Error> {
        memory.write(offset, data)
    }

    fn read(&self, memory: &CopierMemory, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        memory.read(offset, out)
    }

    fn image(
        &self,
        _: &Arc<CopierContext>,
        desc: &ImageDesc,
    ) -> Result<(CopierImage, MemoryRequirements), Error> {
        let texels = u64::from(desc.extent.width) * u64::from(desc.extent.height);
        let flat = desc.extent.depth == 1 && desc.mip_levels == 1 && desc.array_layers == 1;
        let texel = usize::try_from(desc.format.texel_bytes()).map_err(|_| Error::TooLarge)?;
        if !flat || texel != TEXEL {
            return Err(Error::Unsupported);
        }
        let size = texels * TEXEL as u64;
        let len = usize::try_from(size).map_err(|_| Error::TooLarge)?;
        let image = CopierImage {
            extent: desc.extent,
            texels: Mutex::new(alloc::vec![0; len]),
        };
        let requirements = MemoryRequirements {
            size,
            alignment: TEXEL as u64,
            memory_types: 1,
        };
        Ok((image, requirements))
    }

    fn place(&self, _: &CopierImage, _: &CopierMemory, _: u64) -> Result<(), Error> {
        Ok(())
    }

    fn view(&self, _: &CopierImage, _: &ImageDesc, _: &ImageViewDesc) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn buffer_view(&self, _: &CopierMemory, _: u64, _: &BufferViewDesc) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn sampler(&self, _: &Arc<CopierContext>, _: &SamplerDesc) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn set(
        &self,
        _: &Arc<CopierContext>,
        _: &[LayoutBinding],
        _: &[SetResource<'_, Self>],
    ) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn compute(
        &self,
        _: &Arc<CopierContext>,
        _: PipelineStage<'_>,
        _: Keep<'_>,
    ) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn render(
        &self,
        _: &Arc<CopierContext>,
        _: RenderStages<'_>,
        _: Keep<'_>,
    ) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn run(&self, job: Job<Self>) {
        let ran = job
            .commands()
            .iter()
            .try_for_each(|command| execute(&command));
        job.finish(ran.map_err(|_| Loss::Fault));
    }

    fn run_bytes(_: &Arc<CopierContext>, _: Commands<'_, Self>) -> u64 {
        0
    }

    fn lost(&self, _: &Arc<CopierContext>) {}
}
