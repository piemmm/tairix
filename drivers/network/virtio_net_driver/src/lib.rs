//! The virtio-net driver process's manifest request, and the device bring-up
//! its `Run` binary (`src/main.rs`) and any program standing in for it share.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use tairix_abi::CapabilityId;

/// The capabilities the driver runs with, which its signed manifest requests:
/// the register window, the virtqueue slab, the device interrupt, the shared
/// frame region, the reserved device-channel endpoint, publishing its `netchan`
/// node, and its readiness beacon.
pub const REQUIRED_CAPABILITIES: &[CapabilityId] = &[
    CapabilityId::MMIO_MAP,
    CapabilityId::MEM_DMA,
    CapabilityId::IRQ_BIND,
    CapabilityId::SHM,
    CapabilityId::IPC_ENDPOINT,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::HW_EMIT,
    CapabilityId::LOG_EMIT,
];

#[cfg(freestanding)]
pub use program::{run, Serve};

#[cfg(freestanding)]
mod program {
    use tairix_abi::driver::sole_register_window;
    use tairix_abi::driver::virtio::VirtioHost;
    use tairix_abi::driver::virtio_pci::virtio_pci_windows;
    use tairix_abi::{BootFacts, DriverError, DriverHost, MmioMapper};
    use tairix_drvrt::exit::{end, error, step, DriverExit};
    use tairix_drvrt::{RtDriverHost, RtGrantSyscalls};
    use tairix_virtio::{MmioTransport, PciTransport, Transport};
    use tairix_virtio_net::{OpenError, VirtioNet};

    use crate::REQUIRED_CAPABILITIES;

    /// What a program does with the device [`run`] brought up.
    pub trait Serve {
        /// Serve `net`, its interrupt bound as `irq`, on `machine`, for the
        /// life of the process; answers the exit status.
        fn serve<T: Transport>(
            self,
            net: VirtioNet<'_, T>,
            machine: Option<&BootFacts>,
            irq: u64,
        ) -> i32;
    }

    /// Bring up the virtio-net device the node grants and hand it to
    /// `serving`: the grants the kernel minted for the node, its interrupt
    /// bound once for either bus, and the transport keyed by the grants'
    /// shape — the four role-tagged windows of a PCI device, or the one
    /// register window of an MMIO one. A refusal ends the process with its
    /// reason, never a half-bound device.
    pub fn run(serving: impl Serve) -> i32 {
        let caps = REQUIRED_CAPABILITIES.iter().copied().collect();
        // The virtio interconnect snoops the caches: no cache-maintenance shim.
        let Ok(host) = RtDriverHost::from_grants_query(caps, RtGrantSyscalls, None) else {
            return end(DriverExit::NoHost, &[]);
        };
        let Some(irq_line) = host.irq_line() else {
            return end(
                DriverExit::NoResources,
                &[step("virtio-net: the node grants no interrupt line")],
            );
        };
        // A driver that cannot bind its interrupt exits rather than poll.
        let irq_ret = tairix_rt::irq_bind(irq_line);
        if irq_ret <= 0 {
            return end(
                DriverExit::BringupFailed,
                &[step("virtio-net: the interrupt line would not bind")],
            );
        }
        #[allow(clippy::cast_sign_loss)] // `irq_ret > 0` is the minted IrqHandle.
        let irq = irq_ret as u64;
        let machine = host.machine();
        match virtio_pci_windows(host.resources()) {
            Ok(windows) => match PciTransport::map(&windows, &host) {
                Ok(transport) => open(transport, &host, machine.as_ref(), irq, serving),
                Err(_) => end(
                    DriverExit::BringupFailed,
                    &[step("virtio-net: the PCI windows would not map")],
                ),
            },
            Err(DriverError::NotFound) => {
                let Ok((base, len)) = sole_register_window(host.resources()) else {
                    return end(
                        DriverExit::NoResources,
                        &[step("virtio-net: the node names no single register window")],
                    );
                };
                let Ok(window) = host.map_window(base, len) else {
                    return end(
                        DriverExit::BringupFailed,
                        &[step("virtio-net: the register window would not map")],
                    );
                };
                match MmioTransport::new(window) {
                    Ok(transport) => open(transport, &host, machine.as_ref(), irq, serving),
                    Err(_) => end(
                        DriverExit::BringupFailed,
                        &[step("virtio-net: the MMIO transport would not open")],
                    ),
                }
            }
            Err(_) => end(
                DriverExit::NoResources,
                &[step(
                    "virtio-net: the node grants some of the PCI windows, not all four",
                )],
            ),
        }
    }

    /// Open the device over `transport` and hand it to `serving`.
    fn open<T: Transport>(
        transport: T,
        host: &RtDriverHost<RtGrantSyscalls>,
        machine: Option<&BootFacts>,
        irq: u64,
        serving: impl Serve,
    ) -> i32 {
        let vhost: &dyn VirtioHost = host;
        match VirtioNet::open(transport, vhost, machine, tairix_drvrt::local_link_address) {
            Ok(net) => serving.serve(net, machine, irq),
            Err(OpenError::NoAddress(errno)) => end(
                DriverExit::BringupFailed,
                &[
                    step("virtio-net: no randomness for an address of its own"),
                    error(DriverError::from_errno(errno)),
                ],
            ),
            Err(OpenError::Device(_)) => end(
                DriverExit::BringupFailed,
                &[step("virtio-net: the device would not open")],
            ),
        }
    }
}
