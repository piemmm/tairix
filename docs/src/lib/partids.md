# `tairix-partids`

An architecture port describes some parts beyond what the firmware's tables
say — a DMA window a node leaves out, a register block a sensor shares with
its monitor, a pin mux the console needs at boot — and finds each by its
device-tree `compatible`. The part's own driver binds by the same string. Each
such identity is defined once here, with the resource names and extents both
sides read, so the node a port describes and the node its driver matches
cannot drift apart. The crate holds data alone — no logic, address, register
layout or quirk — and an identity one crate alone reads stays in that crate.

| Item | Who names it |
|---|---|
| `bcm2711::PCIE_COMPATIBLE` | The aarch64 port, reading the root complex's windows and message-interrupt line; `drivers/bus/pcie_brcm`. |
| `bcm2711::GENET_COMPATIBLE` | The aarch64 port, granting the MAC its parent bus's DMA aperture; `drivers/network/genet`. |
| `bcm2711::THERMAL_COMPATIBLE` | The aarch64 port, giving the sensor its AVS monitor's register block; `drivers/sensor/bcm2711_thermal`. |
| `bcm2711::GPIO_COMPATIBLE` | The aarch64 port, muxing the UART's pins at boot and lending a Raspberry Pi's header lines; `drivers/gpio/bcm2835`. |
| `bcm2711::V3D_COMPATIBLE` | The aarch64 port, granting the GPU its MMU's output window; the kernel's V3D unit; `drivers/display/v3d`. |
| `bcm2711::V3D_HUB_WINDOW` | The kernel's V3D unit, finding the page of the hub its MMU fills; `drivers/display/v3d`, mapping the hub's registers. |
| `pc::CMOS_RTC_COMPATIBLE` | The x86_64 port, describing the clock behind ports `0x70`–`0x71`; `drivers/rtc/mc146818`. |
| `pc::CMOS_RTC_PORTS` | The x86_64 port, granting the clock's index/data pair; `drivers/rtc/mc146818`, refusing a shorter range. |

The identities the `VideoCore` mailbox's admission tables name — its own, the
SD host's and the display engine's — live with those tables in
`lib/vcmailbox`, which the drivers they admit link anyway.

Tests hold every `compatible` to the `maker,model` spelling device trees use,
to the bound of a match key, and to being named by one part only.
