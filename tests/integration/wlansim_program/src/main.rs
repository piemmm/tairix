//! The Wi-Fi vertical's fixture driver process (`plans/WIRELESS.md` W11).
//!
//! It brings QEMU's virtio-net device up as the virtio-net driver it replaces
//! does, through that driver's own bring-up, wraps it in the fixture radio,
//! and serves the radio's frame and control channels from the device
//! interrupt.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy and
//! fmt still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::driver::DeviceWake;
    use tairix_abi::BootFacts;
    use tairix_drv_network_virtio_net_driver::{run, Serve};
    use tairix_drvrt::exit::{end, step, DriverExit};
    use tairix_test_wlansim_driver::WlanSim;
    use tairix_virtio::Transport;
    use tairix_virtio_net::VirtioNet;

    /// The device served as the fixture radio.
    struct Radio;

    impl Serve for Radio {
        fn serve<T: Transport>(
            self,
            net: VirtioNet<'_, T>,
            machine: Option<&BootFacts>,
            irq: u64,
        ) -> i32 {
            let Ok(radio) = WlanSim::new(net, machine) else {
                return end(
                    DriverExit::BringupFailed,
                    &[step(
                        "wlansim: the radio could not be built over the device",
                    )],
                );
            };
            tairix_wlanchan::serve_radio(radio, DeviceWake::Irq(irq))
        }
    }

    /// Program entry point; on success the serve loop never returns.
    fn main() -> i32 {
        run(Radio)
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
