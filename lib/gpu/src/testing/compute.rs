//! A compute module run over buffers of words, each bound at its index: on
//! the software device, what a device's conformance cases are held to, or
//! dispatched on any device whose test steps its own engine.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, MonotonicClock};
use tairix_parallel::Serial;
use tairix_spirv::{Admitted, Stages};

use crate::{
    Allocation, AllocationDesc, BindSet, BindSetEntry, BindSetLayout, Buffer, BufferDesc,
    BufferUsage, ComputePipeline, ComputePipelineDesc, Context, ContextDesc, Device, Error, Fence,
    LayoutBinding, NoThreads, PipelineLayout, PushConstants, Resource, ShaderModule, SoftwareDesc,
    Submission,
};

/// A clock that never moves, so no deadline passes however slowly the
/// interpreter runs.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// The software device and the context every module runs in.
pub struct SoftwareGpu {
    device: Device,
    context: Context,
}

impl SoftwareGpu {
    /// A software device running subgroups of `subgroup_size` lanes.
    ///
    /// # Errors
    ///
    /// The device's or the context's refusal.
    pub fn new(subgroup_size: u32) -> Result<Self, Error> {
        let device = Device::software(&SoftwareDesc {
            memory_bytes: 1 << 30,
            clock: Arc::new(Still),
            runner: Arc::new(Serial),
            threads: &NoThreads,
            subgroup_size,
        })?;
        let context = device.create_context(&ContextDesc::default())?;
        Ok(Self { device, context })
    }

    /// The longest the device lets a submission run, and how long a wait for
    /// one waits: the clock never moves, so neither is reached.
    fn longest(&self) -> Duration64 {
        self.device.info().limits.max_job_time
    }

    /// `module`'s first entry point run over `buffers`, the one at each index
    /// bound there in set 0, with `push` as its push constants and `groups`
    /// workgroups: what each buffer holds afterwards.
    ///
    /// # Errors
    ///
    /// The device's refusal of any step, `Malformed` for a binding no buffer
    /// can take.
    pub fn run(
        &self,
        module: Admitted,
        push: &[u32],
        buffers: &[&[u32]],
        groups: [u32; 3],
    ) -> Result<Vec<Vec<u32>>, Error> {
        let dispatched = dispatch(
            &self.context,
            module,
            push,
            buffers,
            (groups, self.longest()),
        )?;
        dispatched.fence().wait(self.longest())?;
        dispatched.words()
    }
}

/// A compute module's first entry point made a shader module in a context,
/// with the layouts a pipeline of it is made under: each binding of its set 0
/// a buffer.
pub struct Layouts {
    entry: String,
    bindings: Vec<LayoutBinding>,
    module: ShaderModule,
    set_layout: BindSetLayout,
    layout: PipelineLayout,
}

impl Layouts {
    /// `module`'s first entry point and its layouts made in `context`, taking
    /// `push_bytes` of push constants.
    ///
    /// # Errors
    ///
    /// The device's refusal of any step, `Malformed` for a module of no entry
    /// point or a binding no buffer can take.
    pub fn new(context: &Context, module: Admitted, push_bytes: u32) -> Result<Self, Error> {
        let entry = module.entry_points().first().ok_or(Error::Malformed)?;
        let name = String::from(entry.name());
        let bindings: Vec<LayoutBinding> = entry
            .bindings()
            .iter()
            .map(|binding| {
                LayoutBinding::unsampled(binding, Stages::COMPUTE).ok_or(Error::Malformed)
            })
            .collect::<Result<_, _>>()?;
        let module = context.create_shader_module(module)?;
        let set_layout = context.create_bind_set_layout(&bindings)?;
        let push_constants = if push_bytes == 0 {
            PushConstants::NONE
        } else {
            PushConstants {
                bytes: push_bytes,
                stages: Stages::COMPUTE,
            }
        };
        let layout = context.create_pipeline_layout(&[&set_layout], push_constants)?;
        Ok(Self {
            entry: name,
            bindings,
            module,
            set_layout,
            layout,
        })
    }

    /// A pipeline of the entry point in `context`, the one they were made in.
    ///
    /// # Errors
    ///
    /// The device's refusal.
    pub fn pipeline(&self, context: &Context) -> Result<ComputePipeline, Error> {
        context.create_compute_pipeline(&ComputePipelineDesc {
            module: &self.module,
            entry_point: &self.entry,
            layout: &self.layout,
            specialization: &[],
        })
    }

    /// A set binding each of `buffers`' first bytes, as many as it states, at
    /// its index.
    ///
    /// # Errors
    ///
    /// The device's refusal, `Malformed` for a binding no buffer is given
    /// for.
    pub fn set(&self, context: &Context, buffers: &[(&Buffer, u64)]) -> Result<BindSet, Error> {
        let resources: Vec<[Resource<'_>; 1]> = buffers
            .iter()
            .map(|&(buffer, size)| {
                [Resource::Buffer {
                    buffer,
                    offset: 0,
                    size,
                }]
            })
            .collect();
        let mut entries = Vec::new();
        for binding in &self.bindings {
            let resources = resources
                .get(usize::try_from(binding.binding).map_err(|_| Error::Malformed)?)
                .ok_or(Error::Malformed)?;
            entries.push(BindSetEntry {
                binding: binding.binding,
                resources,
            });
        }
        context.create_bind_set(&self.set_layout, &entries)
    }
}

/// A dispatch [`dispatch`] submitted: the fence it signals, and the memory
/// each of its buffers is held in.
pub struct Dispatched {
    fence: Fence,
    held: Vec<(Allocation, usize)>,
}

impl Dispatched {
    /// The fence the dispatch signals once it is done.
    #[must_use]
    pub const fn fence(&self) -> &Fence {
        &self.fence
    }

    /// The words each buffer holds.
    ///
    /// # Errors
    ///
    /// A read's refusal.
    pub fn words(&self) -> Result<Vec<Vec<u32>>, Error> {
        let mut out = Vec::new();
        for (memory, words) in &self.held {
            let mut bytes = vec![0u8; words * 4];
            memory.read(0, &mut bytes)?;
            out.push(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|word| u32::from_le_bytes(*word))
                    .collect(),
            );
        }
        Ok(out)
    }
}

/// `module`'s first entry point dispatched in `context` over `buffers`, the
/// one at each index bound there in set 0, with `push` as its push constants
/// and `groups` workgroups, submitted to its first queue under `deadline`.
///
/// # Errors
///
/// The device's refusal of any step, `Malformed` for a binding no buffer can
/// take or a submission refused.
pub fn dispatch(
    context: &Context,
    module: Admitted,
    push: &[u32],
    buffers: &[&[u32]],
    (groups, deadline): ([u32; 3], Duration64),
) -> Result<Dispatched, Error> {
    let push_bytes = u32::try_from(push.len() * 4).map_err(|_| Error::Malformed)?;
    let layouts = Layouts::new(context, module, push_bytes)?;
    let pipeline = layouts.pipeline(context)?;
    let mut held = Vec::new();
    let mut made = Vec::new();
    for words in buffers {
        let size = u64::try_from(words.len().max(1) * 4).map_err(|_| Error::Malformed)?;
        let memory = context.allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })?;
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        memory.write(0, &bytes)?;
        let buffer = context.create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage: BufferUsage::ALL,
            },
        )?;
        made.push((buffer, size));
        held.push((memory, words.len()));
    }
    let given: Vec<(&Buffer, u64)> = made.iter().map(|(buffer, size)| (buffer, *size)).collect();
    let set = layouts.set(context, &given)?;
    let push: Vec<u8> = push.iter().flat_map(|word| word.to_le_bytes()).collect();
    let mut commands = context.command_buffer();
    commands.dispatch(&pipeline, &[&set], &push, groups)?;
    let fence = context
        .queue(0, 0)?
        .submit(&Submission {
            command_buffers: &[&commands],
            waits: &[],
            signals: &[],
            deadline,
        })
        .map_err(|_| Error::Malformed)?;
    Ok(Dispatched { fence, held })
}
