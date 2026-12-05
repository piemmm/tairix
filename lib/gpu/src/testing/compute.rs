//! A compute module run on the software device over buffers of words, each
//! bound at its index: what a device's conformance cases are held to.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, MonotonicClock};
use tairix_parallel::Serial;
use tairix_spirv::{Admitted, Stages};

use crate::{
    AllocationDesc, BindSetEntry, BufferDesc, BufferUsage, ComputePipelineDesc, Context,
    ContextDesc, Device, Error, LayoutBinding, NoThreads, PushConstants, Resource, SoftwareDesc,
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
        let context = &self.context;
        let entry = module
            .entry_points()
            .first()
            .ok_or(Error::Malformed)?
            .clone();
        let bindings: Vec<LayoutBinding> = entry
            .bindings()
            .iter()
            .map(|binding| {
                LayoutBinding::unsampled(binding, Stages::COMPUTE).ok_or(Error::Malformed)
            })
            .collect::<Result<_, _>>()?;
        let module = context.create_shader_module(module)?;
        let set_layout = context.create_bind_set_layout(&bindings)?;
        let push_constants = if push.is_empty() {
            PushConstants::NONE
        } else {
            PushConstants {
                bytes: u32::try_from(push.len() * 4).map_err(|_| Error::Malformed)?,
                stages: Stages::COMPUTE,
            }
        };
        let layout = context.create_pipeline_layout(&[&set_layout], push_constants)?;
        let pipeline = context.create_compute_pipeline(&ComputePipelineDesc {
            module: &module,
            entry_point: entry.name(),
            layout: &layout,
            specialization: &[],
        })?;
        let mut held = Vec::new();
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
            held.push((memory, buffer, size));
        }
        let resources: Vec<[Resource<'_>; 1]> = held
            .iter()
            .map(|(_, buffer, size)| {
                [Resource::Buffer {
                    buffer,
                    offset: 0,
                    size: *size,
                }]
            })
            .collect();
        let mut entries = Vec::new();
        for binding in &bindings {
            let resources = resources
                .get(usize::try_from(binding.binding).map_err(|_| Error::Malformed)?)
                .ok_or(Error::Malformed)?;
            entries.push(BindSetEntry {
                binding: binding.binding,
                resources,
            });
        }
        let set = context.create_bind_set(&set_layout, &entries)?;
        let push: Vec<u8> = push.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut commands = context.command_buffer();
        commands.dispatch(&pipeline, &[&set], &push, groups)?;
        let queue = context.queue(0, 0)?;
        queue
            .submit(&Submission {
                command_buffers: &[&commands],
                waits: &[],
                signals: &[],
                deadline: self.longest(),
            })
            .map_err(|_| Error::Malformed)?
            .wait(self.longest())
            .map_err(|_| Error::Malformed)?;
        let mut out = Vec::new();
        for ((memory, _, _), words) in held.iter().zip(buffers) {
            let mut bytes = vec![0u8; words.len() * 4];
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
