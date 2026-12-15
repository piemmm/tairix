# tairix-partids

Part identities: the device-tree `compatible` of each part that an
architecture port finds in order to describe it — a DMA window, a register
block, a pin mux the firmware's tables leave out — and that the part's own
driver binds by, with the resource names and extents both sides read, and the
place of a status register a translation unit reads of its own master and
that master's driver reads too. Each is defined here once, so the node a port
describes and the node its driver matches cannot drift apart.

- `bcm2711` — the BCM2711's root complex, GENET MAC, temperature sensor, GPIO
  controller and V3D GPU, which the aarch64 port describes and the kernel's
  V3D unit is matched by; the V3D's hub and first core windows, which that
  unit and the GPU's driver both find by name; and the place of the core's
  GMP status, which both read.
- `pc` — the CMOS real-time clock and the port pair it occupies, which the
  x86_64 port describes from the legacy I/O ports.

The identities the `VideoCore` mailbox's admission tables name (its own, the
SD host's, the display engine's) live with those tables in `lib/vcmailbox`.

It holds data alone — no logic, address or quirk, and no register layout
beyond such a status register's place — which is what lets a `lib/*` crate
name these parts under the charter, and an identity one crate alone reads
stays in that crate.

`no_std`, no dependencies, no `unsafe`. Tests hold every `compatible` to the
`maker,model` spelling, to a match key's bound, and to being named once.

## Stability

Tier: `experimental`. An identity is fixed by the binding that names the
part; the set grows with the parts a port describes.
