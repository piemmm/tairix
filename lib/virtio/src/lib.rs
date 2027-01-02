//! TAIRiX bus-agnostic virtio split-virtqueue protocol.
//!
//! This crate implements the **virtio 1.x split-virtqueue** protocol
//! one level above any architecture-specific bus seam. It is the
//! shared dependency of `drivers/storage/virtio_blk`,
//! `drivers/network/virtio_net`, the concrete PCI / MMIO transports in
//! `drivers/bus/virtio`, and the kernel-side host in `kernel/virtio`.
//! Hosting the protocol here — in `lib/` rather than in one of the
//! driver crates — is what keeps every consumer on the layering of
//! (`drivers/* → lib/*` only, never another driver)
//! while satisfying the no-duplication rule in.
//!
//! # Surface
//!
//! * [`Transport`] — the bus seam every virtio device speaks through.
//!   The concrete MMIO implementation ([`MmioTransport`]) lives here so
//!   both kernel-side consumers and an arch-neutral user-space driver
//!   process can build it without a `drivers/*` dependency; the
//!   concrete PCI implementation (which needs the bus driver's PCI
//!   capability-window wiring) lives in `drivers/bus/virtio`.
//!   The `mock` feature adds `MockTransport`, the in-process peer the
//!   driver unit tests drive.
//! * [`SplitQueue`] — split-virtqueue descriptor/avail/used management
//!   (virtio 1.1 §2.6).
//! * [`RequestQueue`] — one request at a time on a split virtqueue, each
//!   completion attributed to its own chain.
//! * [`TicketQueue`] — many requests on a split virtqueue at once, each named
//!   by a [`Ticket`] and answered in its own time.
//! * [`PackedQueue`] — packed-virtqueue single-ring management
//!   (virtio 1.1 §2.7).
//! * [`VirtioHost`] — the DMA-allocation seam (re-exported from
//!   [`tairix_abi`]); the `mock` feature's `MockHost` is the in-process
//!   implementation, and
//!   `tairix_kernel_virtio::KernelVirtioHost` is the capability-checked
//!   production host.
//! * [`DmaSlab`] / [`BounceBuffer`] / [`scrub`] — owned device-visible
//!   memory, the zero-on-free staging wrapper, and the one scrub staging
//!   gets once the device hands it back.
//!
//! # Ring formats
//!
//! Both virtqueue wire formats are implemented as parallel siblings
//! (the carve-out): [`SplitQueue`] for the split ring
//! (virtio 1.1 §2.6) and [`PackedQueue`] for the packed ring
//! (virtio 1.1 §2.7). A device advertises the packed format through the
//! `VIRTIO_F_RING_PACKED` feature bit; the two queues share the
//! [`ChainSegment`] / [`UsedToken`] vocabulary and the [`Transport`]
//! seam (whose `queue_set` programs the descriptor / driver-area /
//! device-area addresses for either layout). See
//! `docs/src/drivers/virtio.md`.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

extern crate alloc;

pub mod dma;
pub mod host;
pub mod packed;
pub mod queue;
pub mod request;
pub mod shared_memory;
pub mod ticket;
pub mod transport;
pub mod transport_mmio;
pub mod transport_pci;

#[cfg(test)]
mod register_region;
#[cfg(test)]
mod tests;

pub use dma::{scrub, BounceBuffer, DmaSlab, PoolId, SlabEnd, SlabFreeFn};
pub use host::{CompletionSignal, DmaHost, VirtioHost};
#[cfg(any(test, feature = "mock"))]
pub use host::{MockHost, MockRegion, MockWait};
pub use packed::PackedQueue;
pub use queue::{ChainSegment, SplitQueue, UsedToken};
pub use request::{RequestQueue, MAX_COMPLETION_WAKES};
pub use shared_memory::{Part, SharedMemory};
pub use ticket::{Ticket, TicketQueue};
pub use transport::{
    negotiate, Direction, Negotiated, PciTransportWindows, Status, Transport, VirtioError,
    TRANSPORT_FEATURES, VIRTIO_F_ACCESS_PLATFORM, VIRTIO_F_VERSION_1,
};
#[cfg(any(test, feature = "mock"))]
pub use transport::{
    BeforeAck, ChainView, ConfigResponder, DeviceShim, HoldingShim, MockTransport,
};
pub use transport_mmio::MmioTransport;
pub use transport_pci::{PciTransport, VIRTIO_MSI_NO_VECTOR};
