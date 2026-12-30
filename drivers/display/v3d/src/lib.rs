//! The Raspberry Pi 4's GPU, the V3D 4.2 (`plans/GPU.md` GP9).
//!
//! [`qpu`] is the instruction set its shader processors run: every
//! instruction modelled as the hardware holds it, encoded and decoded totally,
//! and shown in the notation Mesa's V3D tools use. [`compile`] turns a lowered
//! compute, vertex or fragment shader into a [`program::Program`] of those
//! instructions, which [`admit`] checks whole before the driver runs it;
//! [`service`] is the compile sandbox the compiler runs in.
//!
//! [`cl`] is the packets its control list executor runs and the records their
//! draws name, [`lists`] the two lists every frame runs, [`frame`] how a frame
//! falls in tiles, [`target`] how a tile holds each format it renders,
//! [`transfer`] the frames a buffer copy, fill or update runs as through the
//! tile buffer, [`layout`] where an image's texels lie as the TMU derives
//! them, [`texture`] the texture and sampler states it reads them through,
//! [`image`] the images, views, texel buffers and samplers `lib/gpu` makes,
//! [`csd`] the compute jobs a dispatch runs as, [`pipeline`] a compute
//! pipeline's program and memory, [`render`] a render pipeline's programs and
//! state, `pass` the steps a render pass runs as, `pictures` the frames a picture
//! is copied or cleared by and `kept` the memory both lie in, `own` the programs the
//! driver runs itself, [`engine`] the thread that puts work on the GPU's
//! queues, and [`hang`] what it reads of the GPU as a reset stops work. The GPU
//! is served through `lib/gpu` ([`backend`], [`info`]) over a [`platform`]: the
//! kernel's DMA contexts and reset, the GPU's register windows, and the compile
//! sandbox. Its memory is copied as [`carved`] says.

#![no_std]
// Each table of every variant is sized by the compiler's own count of them,
// so none can fall out of step with its enum.
#![feature(variant_count)]
// Memory the host refuses is an error to the client whose object wanted it.
#![feature(allocator_api)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod admit;
pub mod backend;
pub mod carved;
pub mod cl;
pub mod compile;
pub mod csd;
pub mod engine;
mod field;
pub mod frame;
#[cfg(feature = "test-support")]
pub mod gpu_model;
pub mod hang;
pub mod image;
pub mod info;
mod kept;
pub mod layout;
pub mod lists;
#[cfg(feature = "test-support")]
pub mod model;
mod moves;
mod own;
mod pass;
mod pictures;
pub mod pipeline;
pub mod platform;
pub mod program;
pub mod qpu;
pub mod regs;
pub mod render;
#[cfg(freestanding)]
pub mod rt;
pub mod service;
pub mod target;
mod texels;
pub mod texture;
pub mod transfer;

use alloc::sync::Arc;

use tairix_abi::time::MonotonicClock;
use tairix_abi::{
    compatible_key, CapabilityId, DriverBindKey, DriverError, DriverHandle, DriverHost,
};
use tairix_drvrt::Recorder;
use tairix_gpu::{Depth, Device};
use tairix_partids::bcm2711::V3D_COMPATIBLE;

use crate::backend::V3d;
use crate::engine::{Engine, Record};
use crate::own::OwnPrograms;
use crate::platform::Platform;

/// The capabilities the driver runs with, which its signed manifest requests:
/// its register windows, the memory it carves into its contexts and the
/// contexts and reset themselves, its interrupt, the GPU channel it serves,
/// the link to its clock, its compile workers, and the log.
pub const REQUIRED_CAPABILITIES: &[CapabilityId] = &[
    CapabilityId::MMIO_MAP,
    CapabilityId::MEM_DMA,
    CapabilityId::SHM,
    CapabilityId::IRQ_BIND,
    CapabilityId::IPC_ENDPOINT,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::HW_EMIT,
    CapabilityId::SANDBOX_SPAWN,
    CapabilityId::LOG_EMIT,
];

/// The bind priority [`BIND_KEYS`] carries: an exact `compatible` match.
const BIND_PRIORITY: u16 = 10;

/// The driver's canonical bind table, the one source its signed manifest and
/// the autoload match are built from: the V3D's node.
pub const BIND_KEYS: &[DriverBindKey] = &[DriverBindKey::new(
    BIND_PRIORITY,
    compatible_key!(V3D_COMPATIBLE),
)];

/// The node's hub window's name.
pub const HUB_WINDOW: &[u8] = tairix_partids::bcm2711::V3D_HUB_WINDOW;

/// The node's first core's window's name.
pub const CORE_WINDOW: &[u8] = tairix_partids::bcm2711::V3D_CORE_WINDOW;

/// Handle marker [`register`] returns; the host re-issues its own. `"V3D4"`.
const REGISTER_HANDLE_MARKER: u64 = 0x5633_4434_0000_0001;

/// Driver entry point.
///
/// # Errors
///
/// [`DriverError::PermissionDenied`] if the host did not grant
/// [`CapabilityId::DRV_LOAD`].
///
/// # Capabilities
///
/// Requires [`CapabilityId::DRV_LOAD`]; serving the GPU additionally needs
/// [`REQUIRED_CAPABILITIES`].
pub fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
    if !host.has_capability(CapabilityId::DRV_LOAD) {
        return Err(DriverError::PermissionDenied);
    }
    DriverHandle::from_raw(REGISTER_HANDLE_MARKER)
}

/// A step of [`open`] that refused: what could not be done, as the driver's
/// ending names it, and why.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OpenRefused {
    /// The step.
    pub step: &'static str,
    /// Its refusal.
    pub reason: DriverError,
}

impl OpenRefused {
    /// `step`, refused for the reason it gives.
    fn at(step: &'static str) -> impl FnOnce(DriverError) -> Self {
        move |reason| Self { step, reason }
    }
}

/// The GPU over `platform` on a machine of `total_ram_bytes`: the device
/// `lib/gpu` serves, its deadlines read from `clock`, and the engine that
/// alone drives the GPU, its first reset made and its QPUs counted, which its
/// limits are stated from.
///
/// # Errors
///
/// The step that refused: the reset's refusal, or
/// [`DriverError::Unsupported`] for a GPU no V3D 4.2 of one core holding
/// QPUs or a statement `lib/gpu` refuses, and [`DriverError::OutOfMemory`]
/// where the device cannot be held.
pub fn open<P: Platform, L: Recorder<Record>>(
    platform: P,
    mut log: L,
    total_ram_bytes: u64,
    clock: Arc<dyn MonotonicClock + Send + Sync>,
) -> Result<(Device, Engine<P, L>), OpenRefused> {
    let woken = engine::wake(&platform, &mut log)?;
    let core = woken.core;
    let info = info::info(total_ram_bytes, core.qpus)
        .map_err(OpenRefused::at("gpu: its statement could not be made"))?;
    let depths = info.engines(Depth::of_one_context(engine::MAX_JOBS));
    let programs = OwnPrograms::compile(&platform, core)
        .map_err(own::unmade)
        .map_err(OpenRefused::at("gpu: its own programs would not compile"))?;
    if backend::kept_bytes(programs.bytes()) > info::MAX_ALLOCATION_BYTES {
        return Err(OpenRefused {
            step: "gpu: its own programs are past what a context may hold",
            reason: DriverError::Unsupported,
        });
    }
    let (backend, shared) = V3d::new(platform, core, programs);
    let engine = Engine::new(shared, log, woken);
    let device = Device::hardware(backend, info, &depths, clock)
        .map_err(OpenRefused::at("gpu: its device could not be made"))?;
    Ok((device, engine))
}

#[cfg(test)]
mod scene_tests;
