# tairix-drv-bus-sdio-sdhci

The SDIO host on an SDHCI controller (`plans/WIRELESS.md` W17): it brings up
the card on the controller's bus and serves that card to its own driver over
`sdio-v1`.

## Hardware

- **Binds** `brcm,bcm2835-sdhci`, the Raspberry Pi 4's legacy SD host, on
  which the CYW43455 Wi-Fi radio sits (`mmcnr`, SPI 126).
- **The card**: any SDIO card of up to seven I/O functions at 3.3 V. Bring-up
  follows the SDIO Simplified Specification v3.00: `CMD5` until powered up,
  `CMD3`, `CMD7`, the common registers and every function's CIS, the 4-bit bus
  and High Speed (50 MHz) where card and controller have them.
- **The clock**: the SD clock is divided from the clock the node links (the
  clock manager's EMMC clock on a Pi 4), the controller's own capabilities
  figure being wrong there. A linked clock left stopped ends the driver.
- **The pins**: the image's `config.txt` routes GPIO 34–39 to the SD1
  function; the firmware leaves them inputs.

## What it serves

The card's node, published under the host's own: the card's CIS
manufacturer codes as an SDIO match key, an endpoint of
`SDIO_CARD_ENDPOINTS` bound restricted to the holder of its grant, and a
64 KiB shared region. The driver loaded for that node inherits a grant of
each, and is the only caller the kernel admits. It may:

- run batches of up to sixteen `CMD52` and `CMD53` operations, each checked
  before it runs, data moving through the region;
- enable or disable a function (the enable waits, bounded, for it to come
  ready) and set its block size, bounded by its CIS and the controller;
- wait for the card's interrupt, which is armed only while a wait is posted
  and masked from the moment it fires until the next wait.

Function 0's bus settings are the host's: a driver reads every common
register but writes only the interrupt enables, an abort of one function and
the vendor-unique registers. When the card's driver ends, the card is
released: every function and its interrupt disabled, every block size
forgotten, the shared region wiped.

## Transfers

Through the data port: the controller has no capability registers, and the
driver states what it can do (`HOST_QUIRKS`) — a 1024-byte buffer and High
Speed, with the High Speed enable kept clear, and no SDHCI DMA engine. It also
loses a register write that reaches it within two SD clock cycles of the last,
so the engine waits each one out: some six microseconds at the identification
clock, one or two at speed. A failed command or transfer resets the command and
data lines, and a failed transfer aborts the function's on the card.

## The shared line

The controller's line is the EMMC2 floor's, which the kernel drives. The
port states this controller's interrupt gate, its signal enables and its
interrupt status, so the kernel reads whose interrupt each is: the disk's
neither wake this driver nor wait for it. The kernel bounds how long the
driver leaves its own unserviced by clearing the signal enables; the next
wait is told, and the engine writes them back (`docs/src/security/irq.md`).

## Capabilities

`CAP_MMIO_MAP`, `CAP_IRQ_BIND`, `CAP_IPC_ENDPOINT` (to ask the clock its node
links), `CAP_SHM`, `CAP_IPC_BIND_PRIVILEGED`, `CAP_HW_EMIT`, `CAP_LOG_EMIT`.

## Load and unload

Loadable at runtime. Unloading ends the card's channel, which ends its
driver's calls; the card keeps whatever state its last driver left it in
until the next host resets its I/O.

## Tests

A register-level model of the controller with an SDIO card behind it, which
loses a write that follows the last too closely, latches the card's interrupt
behind its status enable, and holds its command line after a failed command:
the bring-up and its refusals, register and byte and block transfers by the
data port and the operations the commands cannot carry, function enables and
block sizes, the CIS walk, the channel's batches and refusals, the card
interrupt's delivery, a silence undone, and a driver's end releasing the card
and wiping its region.

QEMU's `raspi4b` machine has the controller and no SDIO card, so the driver
runs there as far as the card's silence; the rest is metal (`plans/PI.md` P18).
