//! What the driver verticals (`tests/integration/driver_stub_vertical`) and
//! their stub driver (`tests/integration/driver_register_program`) must agree
//! on.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_abi::CapabilityId;

/// The reply port's send gate, which of all the run's tasks only the stub
/// holds.
pub const REPLY_SEND_CAP: CapabilityId = CapabilityId::MEM_DMA;

/// What the stub's signed manifest requests: the send gate and a second
/// driver-class grant, so the stub holds exactly these.
pub const MANIFEST_CAPS: [CapabilityId; 2] = [REPLY_SEND_CAP, CapabilityId::IRQ_BIND];

/// The informational handle the stub's register reply reports.
pub const STUB_HANDLE_RAW: u64 = 0x00D8_0001;
