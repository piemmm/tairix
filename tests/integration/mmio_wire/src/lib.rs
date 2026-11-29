//! What the mmio vertical's kernel grants its program
//! (`tests/integration/mmio_map_program`) and the program asks its driver host
//! for.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_abi::CapabilityId;

/// The aarch64 `virt` board's first virtio-MMIO transport.
pub const VIRT_AARCH64_TRANSPORT: u64 = 0x0a00_0000;

/// The riscv64 `virt` board's first virtio-MMIO transport.
pub const VIRT_RISCV64_TRANSPORT: u64 = 0x1000_1000;

/// The program's capabilities: mapping its register window and carving DMA
/// memory under its grant.
pub const CAPABILITIES: [CapabilityId; 2] = [CapabilityId::MMIO_MAP, CapabilityId::MEM_DMA];
