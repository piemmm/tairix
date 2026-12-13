//! The Raspberry Pi 4's GPU, the V3D 4.2 (`plans/GPU.md` GP9).
//!
//! [`qpu`] is the instruction set its shader processors run: every
//! instruction modelled as the hardware holds it, encoded and decoded totally,
//! and shown in the notation Mesa's V3D tools use. [`compile`] turns a lowered
//! compute shader into a [`program::Program`] of those instructions, which
//! [`admit`] checks whole before the driver runs it; [`service`] is the
//! compile sandbox the compiler runs in.
//!
//! [`cl`] is the control lists its control list executor runs, [`transfer`]
//! the frames a buffer copy, fill or update runs as through the tile buffer,
//! and [`engine`] the thread that runs jobs on the GPU one at a time. The GPU
//! is served through `lib/gpu` ([`backend`], [`info`]) over a [`platform`]:
//! the kernel's DMA contexts and reset, and the GPU's register windows.

#![no_std]
// Each table of every variant is sized by the compiler's own count of them,
// so none can fall out of step with its enum.
#![feature(variant_count)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod admit;
pub mod backend;
pub mod cl;
pub mod compile;
pub mod engine;
mod field;
pub mod frame;
#[cfg(feature = "test-support")]
pub mod gpu_model;
pub mod info;
#[cfg(feature = "test-support")]
pub mod model;
pub mod platform;
pub mod program;
pub mod qpu;
pub mod regs;
#[cfg(freestanding)]
pub mod rt;
pub mod service;
pub mod transfer;

use alloc::sync::Arc;

use tairix_abi::time::MonotonicClock;
use tairix_abi::{
    compatible_key, CapabilityId, DriverBindKey, DriverError, DriverHandle, DriverHost,
};
use tairix_drvrt::Recorder;
use tairix_gpu::Device;
use tairix_partids::bcm2711::V3D_COMPATIBLE;

use crate::backend::V3d;
use crate::engine::{Engine, Record};
use crate::platform::Platform;

/// The capabilities the driver runs with, which its signed manifest requests:
/// its register windows, the memory it carves into its contexts and the
/// contexts and reset themselves, its interrupt, the GPU channel it serves,
/// the link to its clock, and the log.
pub const REQUIRED_CAPABILITIES: &[CapabilityId] = &[
    CapabilityId::MMIO_MAP,
    CapabilityId::MEM_DMA,
    CapabilityId::SHM,
    CapabilityId::IRQ_BIND,
    CapabilityId::IPC_ENDPOINT,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::HW_EMIT,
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
pub const CORE_WINDOW: &[u8] = b"core0";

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
/// alone drives the GPU, its first reset made.
///
/// # Errors
///
/// The step that refused: the reset's refusal, or
/// [`DriverError::Unsupported`] for a GPU no V3D 4.2 of one core or a
/// statement `lib/gpu` refuses, and [`DriverError::OutOfMemory`] where the
/// device cannot be held.
pub fn open<P: Platform, L: Recorder<Record>>(
    platform: P,
    log: L,
    total_ram_bytes: u64,
    clock: Arc<dyn MonotonicClock + Send + Sync>,
) -> Result<(Device, Engine<P, L>), OpenRefused> {
    let info = info::info(total_ram_bytes)
        .map_err(OpenRefused::at("gpu: its statement could not be made"))?;
    let depths = info.engines(1);
    let (backend, shared) = V3d::new(platform);
    let engine = Engine::open(shared, log)?;
    let device = Device::hardware(backend, info, &depths, clock)
        .map_err(OpenRefused::at("gpu: its device could not be made"))?;
    Ok((device, engine))
}
