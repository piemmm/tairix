//! Real-firmware-tree regression probe: run the production boot-path
//! discovery walks — console selection, the BCM2711 GPIO controller, the
//! `VideoCore` mailbox, the `/memory` window, the SD card's rails, the DMA
//! windows of the EMMC2 node, the GENET MAC and the PCIe bridge, and the
//! Wi-Fi radio's SDIO host with its shared line — over
//! the *pinned* Pi 4
//! firmware DTB, exactly as `aarch64::boot::configure_mmio_from_dtb` does
//! on metal. The synthetic `raspi_like_arm` fixture covers the shapes;
//! this test pins the walks against the real 55 KiB tree (its node
//! order, depth, and property layout), where a parser defect would
//! otherwise only surface as a silent on-metal boot death.
//!
//! The blob is the checksummed firmware input `tools/xtask` stages for the Pi
//! image build, located by `tairix_fuzzseed::firmware`'s one rule. The gate's
//! test stage stages it and names it, and a run so handed the firmware fails
//! without the tree rather than passing; only an offline `cargo test` with
//! no cache skips, since an absent download must not fail it.
//!
//! Note: the on-disk file's `/memory@0` carries a zero `reg` — the
//! firmware patches the real RAM ranges in at boot — so the memory walk
//! is asserted for *shape* (`Some`), not for a size.

use tairix_abi::hwlink::{sole_link, LinkRole};
use tairix_abi::{DmaCoherence, HwNode, HwResourceKind, IrqQuiesce};
use tairix_arch_aarch64::{console, firmware, platform, uart_init};
use tairix_arch_api::platform::{DiscoveryError, HwNodeSink, PlatformDiscovery};
use tairix_fdt::Fdt;
use tairix_partids::bcm2711::{GENET_COMPATIBLE, PCIE_COMPATIBLE, SDIO_HOST_COMPATIBLE};
use tairix_vcmailbox::SD_HOST_COMPATIBLE;

/// The pinned tree; `None`, with a note saying so, where none is staged.
fn pinned_tree() -> Option<Vec<u8>> {
    let workspace = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let blob = tairix_fuzzseed::firmware::pi4_dtb(workspace);
    if blob.is_none() {
        eprintln!("SKIP: no pinned Pi 4 firmware tree is staged");
    }
    blob
}

/// Every node the production walk emits from `fdt`.
fn walked(fdt: Fdt<'_>) -> Vec<HwNode> {
    let mut sink = Collect::default();
    platform::FdtDiscovery::new(fdt)
        .discover(&mut sink)
        .expect("the real tree walks");
    sink.nodes
}

/// The node of `nodes` matching `compatible`.
fn emitted<'a>(nodes: &'a [HwNode], compatible: &[u8]) -> &'a HwNode {
    nodes
        .iter()
        .find(|n| {
            n.match_keys()
                .iter()
                .any(|k| k.compatible_bytes() == compatible)
        })
        .expect("emitted")
}

#[test]
fn real_pi4_dtb_discovery() {
    let Some(blob) = pinned_tree() else {
        return;
    };
    let fdt = Fdt::new(&blob).expect("real DTB parses");

    let con = console::find_console(&fdt).expect("console discovered");
    assert_eq!(
        con.base, 0xfe20_1000,
        "PL011 UART0 at its bus-translated base"
    );
    assert_eq!(con.model, console::ConsoleModel::Pl011);

    let gpio = uart_init::find_gpio(&fdt).expect("BCM2711 GPIO controller discovered");
    assert_eq!(gpio.base, 0xfe20_0000);

    let mailbox = firmware::find_mailbox(&fdt).expect("VideoCore mailbox discovered");
    assert_eq!(mailbox.base, 0xfe00_b880);

    assert!(
        fdt.first_memory_region().is_some(),
        "a /memory node walks (the firmware patches its reg at boot)"
    );

    // The on-disk tree is the B0 stepping's; the firmware rewrites
    // `/emmc2bus` for later parts before the kernel reads it.
    let nodes = walked(fdt);
    let emmc2 = emitted(&nodes, SD_HOST_COMPATIBLE);

    // The card's rails, the firmware's to drive: VDD_SD_IO_SEL on expander
    // line 4, high selecting 1.8 V, and SD_PWR_ON on line 6, high powering
    // the card.
    let io = emmc2.io_rail().expect("the I/O rail");
    let power = emmc2.power_rail().expect("the power rail");
    assert_eq!(
        (io.line, io.level_1v8, io.level_3v3),
        (4, Some(true), Some(false))
    );
    assert_eq!((power.line, power.active_low), (6, false));
    // The one line the bring-up binds, signalled by level until its status is
    // cleared.
    let wired: Vec<_> = emmc2
        .resources()
        .iter()
        .filter(|r| r.kind() == Some(HwResourceKind::Irq) && !r.is_message())
        .collect();
    assert_eq!(wired.len(), 1, "one wired interrupt line");
    assert!(!wired[0].is_edge_triggered(), "signalled by level");
    assert_eq!(
        dma_grants(emmc2),
        [(0x4000_0000, 0x4000_0000, Some(0xc000_0000))]
    );

    // No BCM2711 master states `dma-coherent`, so by Arm's convention none
    // snoops: every DMA grant the board's masters carry says so.
    for compatible in [
        SD_HOST_COMPATIBLE,
        GENET_COMPATIBLE,
        PCIE_COMPATIBLE,
        tairix_vcmailbox::MAILBOX_COMPATIBLE,
    ] {
        let coherence: Vec<DmaCoherence> = emitted(&nodes, compatible)
            .resources()
            .iter()
            .filter_map(tairix_abi::HwResource::dma_coherence)
            .collect();
        assert!(!coherence.is_empty(), "{compatible:?} states its DMA");
        assert!(
            coherence.iter().all(|&c| c == DmaCoherence::Unsnooped),
            "{compatible:?} does not snoop"
        );
    }
}

#[test]
fn real_pi4_dma_windows() {
    let Some(blob) = pinned_tree() else {
        return;
    };
    let fdt = Fdt::new(&blob).expect("real DTB parses");
    let early = platform::pcie_bringup(&fdt).expect("the PCIe bridge's windows");
    let nodes = walked(fdt);

    // `/scb` reaches the peripherals at bus 0x4_7c00_0000 and passes memory
    // below 16 GiB through: the MAC is granted both windows, not one span.
    assert_eq!(
        dma_grants(emitted(&nodes, GENET_COMPATIBLE)),
        [
            (0x4_0000_0000, 0x4_0000_0000, None),
            (0xff80_0000, 0x0380_0000, Some(0x4_7c00_0000)),
        ]
    );
    // DMA4 reaches memory and peripherals through `/scb` as the MAC does; the
    // legacy engines through `/soc`, which rebases both.
    assert_eq!(
        dma_grants(emitted(&nodes, b"brcm,bcm2711-dma")),
        dma_grants(emitted(&nodes, GENET_COMPATIBLE))
    );
    assert_eq!(
        dma_grants(emitted(&nodes, b"brcm,bcm2835-dma")),
        [
            (0x4000_0000, 0x4000_0000, Some(0xc000_0000)),
            (0xff80_0000, 0x0380_0000, Some(0x7c00_0000)),
        ]
    );
    // The bridge's inbound window, the low 3 GiB at PCIe address 0, and its
    // outbound window, through `/scb`'s identity window at 0x6_0000_0000.
    let pcie = emitted(&nodes, PCIE_COMPATIBLE);
    assert_eq!(dma_grants(pcie), [(0xc000_0000, 0xc000_0000, Some(0))]);
    let outbound: Vec<(u64, u64, u64)> = pcie
        .resources()
        .iter()
        .filter(|r| r.kind() == Some(HwResourceKind::BusWindow))
        .map(|r| (r.base(), r.length(), r.translated_base()))
        .collect();
    assert_eq!(outbound, [(0x6_0000_0000, 0x4000_0000, 0xc000_0000)]);
    assert_eq!(
        (
            early.dma_aperture_top,
            early.inbound_size,
            early.inbound_pcie_base,
            early.outbound_cpu_base,
            early.outbound_pcie_base,
            early.outbound_size,
        ),
        (
            0xc000_0000,
            0xc000_0000,
            0,
            0x6_0000_0000,
            0xc000_0000,
            0x4000_0000
        ),
        "the early read agrees with the walk"
    );
}

/// The Wi-Fi radio's host: the legacy SD controller, on the EMMC2 host's
/// line, which it can share because it states the write that silences it.
#[test]
fn real_pi4_radio_host() {
    let Some(blob) = pinned_tree() else {
        return;
    };
    let nodes = walked(Fdt::new(&blob).expect("real DTB parses"));
    let host = emitted(&nodes, SDIO_HOST_COMPATIBLE);
    let windows: Vec<(u64, u64)> = host
        .resources()
        .iter()
        .filter(|r| r.kind() == Some(HwResourceKind::Mmio))
        .map(|r| (r.base(), r.length()))
        .collect();
    assert_eq!(windows, [(0xfe30_0000, 0x100)]);
    let line = |node: &HwNode| -> Vec<u64> {
        node.resources()
            .iter()
            .filter(|r| r.kind() == Some(HwResourceKind::Irq) && !r.is_message())
            .map(tairix_abi::HwResource::base)
            .collect()
    };
    assert_eq!(line(host).len(), 1, "one wired line");
    assert_eq!(
        line(host),
        line(emitted(&nodes, SD_HOST_COMPATIBLE)),
        "the EMMC2 host's"
    );
    let quiesce: Vec<IrqQuiesce> = host
        .resources()
        .iter()
        .filter_map(|r| r.quiesce().ok())
        .collect();
    assert_eq!(
        quiesce,
        [IrqQuiesce {
            address: 0xfe30_0038,
            value: 0
        }]
    );
    // Through `/soc`, as the legacy DMA engines are: memory, and the
    // peripherals.
    assert_eq!(
        dma_grants(host),
        dma_grants(emitted(&nodes, b"brcm,bcm2835-dma"))
    );
    let clock = sole_link(host.resources(), LinkRole::Clock).expect("its clock");
    assert_eq!(clock.selector(), [28], "the clock manager's EMMC clock");
    // The tree describes the radio as the host's child; its driver binds the
    // card the host publishes, by the identity the card reports.
    let card = emitted(&nodes, b"brcm,bcm4329-fmac");
    assert_eq!(card.parent(), host.id());
}

/// Each DMA grant's top and extent, and the bus address a translated window
/// starts at.
fn dma_grants(node: &HwNode) -> Vec<(u64, u64, Option<u64>)> {
    node.resources()
        .iter()
        .filter(|r| r.kind() == Some(HwResourceKind::Dma))
        .map(|r| {
            let bus = r.is_translated_dma_window().then(|| r.translated_base());
            (r.base(), r.length(), bus)
        })
        .collect()
}

#[derive(Default)]
struct Collect {
    nodes: Vec<HwNode>,
}

impl HwNodeSink for Collect {
    fn emit(&mut self, node: HwNode) -> Result<(), DiscoveryError> {
        self.nodes.push(node);
        Ok(())
    }
}
