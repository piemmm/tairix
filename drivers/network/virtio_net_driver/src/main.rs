//! The `Run` binary of the virtio-net driver, autoloaded into user space by
//! `devmgr` when a virtio-net device is discovered (`plans/NETWORK.md` N4d).
//!
//! It brings the device up over either virtio bus (the crate's `run`) and
//! serves `netchan-v1` to the network stack from the device interrupt
//! (`tairix_netchan::serve`), never polling. On the host it is an inert stub
//! so `cargo build --workspace`, clippy and fmt still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::BootFacts;
    use tairix_drv_network_virtio_net_driver::{run, Serve};
    use tairix_virtio::Transport;
    use tairix_virtio_net::VirtioNet;

    /// The device's frames, served to the network stack.
    struct Netchan;

    impl Serve for Netchan {
        fn serve<T: Transport>(
            self,
            net: VirtioNet<'_, T>,
            _machine: Option<&BootFacts>,
            irq: u64,
        ) -> i32 {
            tairix_netchan::serve(net, irq)
        }
    }

    /// Program entry point; on success the serve loop never returns.
    fn main() -> i32 {
        run(Netchan)
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
