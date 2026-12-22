//! The BCM2711's parts, as its device tree names them.

identities! {
    /// The PCIe root complex, whose address windows and message-interrupt
    /// line the port reads from its node.
    PCIE_COMPATIBLE = b"brcm,bcm2711-pcie";

    /// The GENET v5 Ethernet MAC, granted the DMA aperture its parent bus
    /// declares, since its own node declares none.
    GENET_COMPATIBLE = b"brcm,bcm2711-genet-v5";

    /// The temperature sensor, given the register block of the AVS monitor
    /// it sits in, since its own node has none.
    THERMAL_COMPATIBLE = b"brcm,bcm2711-thermal";

    /// The GPIO controller: the port muxes the UART's pins on it at boot and
    /// lends a Raspberry Pi's header lines through it.
    GPIO_COMPATIBLE = b"brcm,bcm2711-gpio";

    /// The V3D 4.2 GPU, granted the window its MMU's output reaches; the
    /// kernel's unit for that MMU is matched by it too.
    V3D_COMPATIBLE = b"brcm,2711-v3d";

    /// The SDHCI host the Wi-Fi radio hangs from, whose interrupt line is the
    /// EMMC2 host's: the port states the write that silences it, and the
    /// SDIO host driver binds it.
    SDIO_HOST_COMPATIBLE = b"brcm,bcm2835-sdhci";
}

/// The V3D's `reg-names` for the window its cores share: the driver drives
/// the hub's registers, and the kernel's unit for its MMU fills a page of it
/// and reads the TFU's status in another.
pub const V3D_HUB_WINDOW: &[u8] = b"hub";

/// The V3D's `reg-names` for its first core's window: the driver drives the
/// core's registers, and the kernel's unit for its MMU reads the core's GMP
/// status there.
pub const V3D_CORE_WINDOW: &[u8] = b"core0";

/// Where in [`V3D_CORE_WINDOW`] the core's GMP states the memory accesses it
/// has outstanding: the kernel's unit confirms a switch or a removal only once
/// it states none, and the driver reads it in a hang report.
pub const V3D_GMP_STATUS: usize = 0x800;
