//! The node a board's transport is discovered as, and the run.

use core::marker::PhantomData;

use tairix_abi::hwtree::HwResource;
use tairix_abi::{DmaCoherence, HwDeviceClass, HwNode, HW_NODE_ROOT, PAGE_SIZE};
use tairix_caps::CapabilitySet;
use tairix_itest_user_chassis::{Failure, Machine, Step, Vertical};
use tairix_kernel::hwtree_store::HW_TREE;
use tairix_kernel_core::{DriverNode, InitSpawnCtx};
use tairix_test_mmio_wire::CAPABILITIES;

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// The program's place in the driver store, which names its process.
const PATH: &str = "/System/Drivers/bus/mmio-map";

/// The first word a driver host hands a driver.
const PROGRAM: &[u8] = b"mmio-map";

const ROOT: u32 = 1;

/// The node the program is admitted as the driver of.
const DEVICE: u32 = 2;

/// A virtio-MMIO transport's register block.
const WINDOW_LEN: u64 = 0x200;

/// The most one carve under the node's DMA grant may take.
const DMA_LEN: u64 = 2 * PAGE_SIZE as u64;

/// What a board's firmware tree says of the device the program drives.
pub trait Board: 'static {
    /// The base of one of the board's virtio-MMIO transports, whose
    /// `MagicValue` register reads the same whether or not a device sits
    /// behind it.
    const TRANSPORT: u64;
    /// The coherence the port's discovery gives a node that states none: the
    /// memory type a carve for the device is mapped with.
    const COHERENCE: DmaCoherence;
}

/// The aarch64 `virt` board.
pub enum VirtAarch64 {}

impl Board for VirtAarch64 {
    const TRANSPORT: u64 = tairix_test_mmio_wire::VIRT_AARCH64_TRANSPORT;
    const COHERENCE: DmaCoherence = DmaCoherence::Unsnooped;
}

/// The riscv64 `virt` board.
pub enum VirtRiscv64 {}

impl Board for VirtRiscv64 {
    const TRANSPORT: u64 = tairix_test_mmio_wire::VIRT_RISCV64_TRANSPORT;
    const COHERENCE: DmaCoherence = DmaCoherence::Snooped;
}

/// The program admitted as the driver of `B`'s transport, required to exit 0.
pub struct MmioMap<B>(PhantomData<B>);

impl<B: Board> Vertical for MmioMap<B> {
    const NAME: &'static str = "mmio-map";

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let mut device = HwNode::new(DEVICE, ROOT, HwDeviceClass::Other);
        for resource in [
            HwResource::mmio(B::TRANSPORT, WINDOW_LEN),
            HwResource::dma(u64::MAX, DMA_LEN, B::COHERENCE),
        ] {
            device
                .push_resource(resource)
                .map_err(|_| Failure::Refused("the device node took no resource"))?;
        }
        HW_TREE
            .seed(alloc::vec![
                HwNode::new(ROOT, HW_NODE_ROOT, HwDeviceClass::Root),
                device
            ])
            .map_err(|_| Failure::Refused("the hardware tree could not be seeded"))?;
        // What the autoload gate grants a driver: the node's own request, as
        // the inventory resolves it.
        let grants = HW_TREE
            .resolve_resources(DEVICE)
            .ok_or(Failure::Refused("the inventory resolved no request"))?;
        let pid = machine
            .spawner()
            .spawn_driver_process(
                PATH,
                PROGRAM_RXE,
                CAPABILITIES.into_iter().collect::<CapabilitySet>(),
                &grants,
                &[PROGRAM],
                Some(DriverNode {
                    id: DEVICE,
                    tree: &HW_TREE,
                }),
            )
            .map_err(|_| Step::Spawn)?;
        machine.reap_to_exit(pid)
    }
}
