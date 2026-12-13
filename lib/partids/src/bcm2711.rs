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
}

/// The V3D's `reg-names` for the window its cores share: the driver drives
/// the hub's registers, and the kernel's unit for its MMU fills a page of it.
pub const V3D_HUB_WINDOW: &[u8] = b"hub";
