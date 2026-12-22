# `tairix-drvrt`

`lib/drvrt` is the **user-space driver runtime host**: the rt-backed
`DriverHost` a first-party driver process links so it can run in user space
(the `AGENTS.md` §4 microkernel goal) instead of in the kernel. It is the
analogue of an in-kernel driver host that maps device memory directly, but
maps and carves without ambient authority, built on the `resource_grants` /
`mmio_map` / `dma_alloc` syscall surface delivered in `plans/PI.md` P10
chunks 5d-0 / 5d-2.

## Why it exists

An in-kernel driver's host maps device memory by reaching the kernel's frame
allocator and identity map directly. A user-space driver cannot — and must
not (§4: no ambient authority). Instead, when the device manager autoloads a
driver for a hardware-tree node (§18.3), the kernel mints the driver one
unforgeable, owner-checked **grant handle** per `HwResource` the node requested
(a register window, an outbound bus window, a DMA constraint) — and no more.
The driver maps a register window with `mmio_map(handle)` and carves a coherent
DMA buffer with `dma_alloc(handle, len, …)`, passing those handles. Every
capability check and every bound is enforced kernel-side, on the far side of
the trap (§5.4).

The driver process learns *which* handles it holds by calling `resource_grants`
at start-up: the kernel serialises the task's minted grant set (handle +
`HwResource` per record) and the host decodes it. `RtDriverHost::from_grants_query`
is the production constructor that issues that syscall into a fixed
`MAX_GRANTS` buffer and builds the grant table from the delivery — the path a
`devmgr`-autoloaded driver uses. `MAX_GRANTS` is the hardware tree's own
per-node bound, `HW_NODE_MAX_RESOURCES`, since the kernel mints one grant per
resource of the matched node. (`RtDriverHost::new` takes a caller-supplied
grant slice instead, for tests and verticals.)

`RtDriverHost::grant_handle(resource)` answers the handle of the grant naming
exactly `resource`, for a syscall that takes one. A node reaching memory and
peripherals through separate translated `Dma` windows names which one reaches
memory with `select_dma_window` before its first carve, and every carve and
free then goes through it. Without a selection a carve goes under the window
`tairix_abi::dma_carve_window` picks: the node's first `Dma` grant reaching up
from the bottom of memory, since the allocator places a block below a ceiling
and above no floor; failing that, its first. A driver carving under a grant
handle it names itself — the xHCI aperture, a GPU's buffers — takes the same
window.

`RtDriverHost::resources()` exposes the granted `HwResource`s read-only, so a
driver derives its concrete bring-up inputs — its register BAR window and DMA
aperture bound — from the same grant set the host maps over, without a second
`resource_grants` syscall (§2.16). `RtDriverHost::property(key)` answers a
fact the node states (`HwProperty::UsbInterface`, the interface a USB class
driver's requests address; `HwProperty::UsbSpeed`, the bus speed that fixes
how long its endpoints' intervals are).

`RtDriverHost::shared_buffer(least)` maps the node's shared buffer whole and
hands it out once, as one exclusive slice for the life of the process, so a
class driver never builds its own slice over a kernel-mapped address; a second
call is refused, and a region shorter than `least` too.

`tairix_drvrt::RtDriverHost` turns that grant table into the traits a bus
driver's `register()` and a device driver's bring-up consume:

- **`MmioMapper`** — `map_window(phys_base, len)` finds the grant whose window
  covers the request, maps just that sub-region with `mmio_map`, afresh for
  every request so no two windows reach one mapping and none is shorter than
  asked, and returns a `RegisterWindow` over it. For an outbound
  `HwResourceKind::BusWindow` grant it translates the BAR's PCIe-bus address to
  the mapped CPU window — the bridge's bus→CPU translation (§18.1), performed
  here rather than in the architecture-neutral PCI walk.
- **`WindowGrant`** — `window_grant(name, syscalls)` hands the thread driving
  a device its named register window's grant, to `map` parts of and `unmap`
  them: a device whose reset the kernel holds is reset only with every window
  of it given back, so its driver gives them back around each reset and maps
  them again after, which `MmioMapper`, never giving a window back, cannot.
- **`VirtioHost`** — `alloc_dma_zeroed(size)` carves the device-shared DMA
  region with `dma_alloc` against the DMA grant and returns a `DmaSlab` whose
  `phys()` is the device-visible base the controller programs; every carve
  states the narrowest reach the driver declared through `narrow_dma_reach`
  (all 64 bits until it does), so a controller that drives fewer address bits
  is never handed memory past them; and
  `device_quiesced()` issues `dma_quiesced` for a driver holding
  `CAP_MEM_DMA`, releasing what a dead predecessor left in its node's DMA
  quarantine. A non-coherent
  interconnect's cache-maintenance shim (e.g. the BCM2711 PCIe master) is
  supplied by the architecture-aware driver process, never synthesised here, so
  the crate stays platform-neutral (§2.20). It deliberately provides no virtio
  queue-completion wait: the host serves a polling / `irq_wait`-driven driver.
- **`MemoryMapper`** — `map_memory(region, offset, len, caching)` maps a part
  of a granted `HwResourceKind::MemoryRegion` with `mmio_map`, with the
  `RegionCaching` its device states, and returns a `MemoryWindow` over it;
  `unmap_memory` hands it back with `mmio_unmap`. A part the kernel will not
  unmap comes back still mapped, so its bytes are never reused while a
  mapping reaches them.
Beyond the three traits it also surfaces the facts a node carried alongside
its handles. `irq_line()` reports the granted interrupt line the driver binds
and parks on, and `link_address()` the firmware-published link-layer address a
network node carried (`HwResourceKind::LinkAddress`) — a NIC whose factory MAC
is not readable from its own registers, such as the BCM2711's GENET, learns it
here rather than inventing one. Both report `None` when the node granted none,
so a driver refuses rather than guessing. A device that names no address at
all is given one by its driver: `local_link_address()` draws a locally
administered individual address from the kernel's randomness, the one rule
every such driver shares.

- **`DriverHost`** — reports the load-time capability set
  (`has_capability`), `DriverKind::UserSpace`, and hands its own `MmioMapper`
  back through `mmio_mapper()`; a virtio driver takes the host itself as its
  `VirtioHost`. Its `emit_node`
  forwards to the `hw_emit_node` syscall, so a user-space **bus** driver
  publishes each device it enumerates into the live hardware tree and the
  device manager autoloads the matching driver in turn (recursive,
  data-driven discovery — `AGENTS.md` §18.1 / §18.3). The host adds no
  authority: the kernel admits the node only when every requested
  `HwResource` is covered by one of this driver's own grants, so a child can
  never carry more authority than its emitter (§4); a refusal surfaces as
  `DriverError::PermissionDenied`.

## How a driver ends

Every driver ends through `exit`, one vocabulary whatever device it drives, so
a supervisor reading an exit status reads one table and no driver ends in
silence. `exit::end(kind, detail)` records the ending once, as the kind's own
stated reason with its name (`exit=`), the node the driver was loaded for
(`node=`) and up to four detail fields — `exit::step` names the step that
failed and `exit::error` the typed refusal — and answers the status to exit
with:

| Kind | Status | Record |
|---|---|---|
| `Declined` — the node offers nothing the driver serves; it is left unbound | 0 | 24001, Info |
| `Removed` — the device left while it was served | 0 | 24002, Info |
| `NoHost` — the node's grants could not be read | 80 | 24000, Error |
| `NoResources` — the node lacks a resource, duty or link the driver needs | 81 | 24000, Error |
| `BringupFailed` — the device would not come up | 82 | 24000, Error |
| `NoService` — the driver's service could not be stood up | 83 | 24000, Error |
| `ServeFailed` — the loop serving the device failed | 84 | 24000, Error |
| `DeviceFault` — the device failed while it was served | 85 | 24000, Error |

A driver declares no exit code of its own; `cargo xtask driver-exits` in `ci`
refuses one in any crate built on this runtime. A driver needs
`CAP_LOG_EMIT` for the record to reach the log. However a driver ends, the
kernel clears its node's driven mark with the process, so the device manager
records the node as ended without being told, and reloads one whose ending a
fresh instance may cure — `NoService`, `ServeFailed`, `DeviceFault`, or a crash
— within a restart budget (`docs/src/drivers/hardware-detection.md`).

## Link suppliers

A driver other nodes link to — a clock, DMA, codec, interrupt or I²C
controller — serves its node's endpoint as a link supplier (`plans/SUPPLIERS.md`). What
every supplier needs is defined here once:

- **`SupplierHost`** is what a supplier asks the kernel about the call it is
  serving: who the caller is, whether it holds a grant covering the record it
  quotes (`call_peer_holds`), the reply, and a watch on the caller's end.
  `RtSupplier` forwards each question to `tairix_rt`.
- **`Supplier`** is the supplier as its loop drives it: serve a call, drop an
  ended peer's holds, service a bound interrupt line, and keep a deadline — a
  check its hardware raises no interrupt for, due at an instant on the
  monotonic clock (`deadline_us`), run when it comes (`expired`), which moves
  the deadline on or clears it — and, for a supplier that sends messages, keep
  a room member armed on each port it holds one for that had no room
  (`rooms`), offering it again when room comes or the pause for kernel memory
  has run (`room`). **`Recorder<R>`** is where its decisions of kind `R` go.
- **`serve::DutyNode`** is a supplier driver's bring-up: the node's grants
  read and its duty of the role the driver serves found
  (`DutyNode::open`), its one register window mapped, and every failure
  ending the driver through `exit::end`.
- **`refusal`** is the errno a protocol reply carries for a refusal from the
  hardware a supplier drives: what the hardware cannot do is `NotSupported`,
  what another holder has `Busy`, anything else its own `Errno`.
- **`irqline::IrqLines`** is what every `irqline-v1` supplier keeps about
  its lines: which consumer holds each, the trigger it holds it with, and
  the wait it has posted. A wait is believed only for a line the kernel
  attests its caller holds; a line stays with a holder that lives and is
  taken from one that ended (`Reclaimed`); a firing answers the posted wait,
  or is latched to answer the next one at once; and an ended consumer's
  lines are released and its watch dropped. The controller's registers stay
  its own behind **`irqline::LineHardware`** — the selector's shape,
  readying a line, arming it for a wait, masking it on release — and its
  decisions are **`irqline::LineRecord`**s.
- **`serve::Service`** binds the endpoint so only a caller whose grant covers
  it may call, gathers it, peer exits and the supplier's bound interrupt lines
  into one wait set (`Service::bind`), and serves the supplier until the
  service ends (`Service::run`), answering why. The wait is a one-shot
  timeout to the supplier's deadline, so the core sleeps until it, and a
  deadline that has come is run before the next wait, so a stream of calls
  cannot starve it. The room members the supplier asks for join the same wait
  set, and a pause it owes for kernel memory shortens the timeout. A wait set
  that answers `Silenced` sends the loop to each interrupt line in turn, so
  the supplier is told whose device the kernel silenced on a line it shares
  with a kernel service (`silenced`, which by default ends the service) and
  given any fire taken in asking. A driver logs its readiness
  between the two, so readiness means bound. `serve::log_event` and
  `serve::instance_field` write its records.
- **`serve::DeviceChannel`** is a device channel — an endpoint the driver
  loaded for a node serves to the services that use the device: the id its
  node is given in a block, bound restricted-sender requiring their
  capability. Its bind answers a **`serve::BoundChannel`**, which takes the
  endpoint down (`call_destroy`) when it is dropped, so a driver that cannot
  serve the channel after all, and lives on — the display driver whose GPU
  goes unserved — leaves nothing bound for a caller to wait on. Where other
  principals hold that capability too, the
  protocol's own loop admits its callers: the network channel answers the
  network stack alone. **`serve::publish_channels`** then publishes the
  node of every channel the device serves (`serve::ChannelNode`: its class,
  `compatible`, endpoint and facts), so a service finds a channel in the tree
  only once it serves, and settles the driver's node once all of them are
  there: the device manager reads a device's channels only after its driver
  settles, so it never sees a radio with only its frames, and holds the
  boot's settling until each publishing driver has settled.
  **`serve::publish_channel`** is the same for a device with one channel.
  Each answers why it was refused, the kernel's refusal as the kernel gave
  it, so a driver that ends or goes unserved over one states why. The audio,
  network, wireless and GPU channels, the GPIO header and every temperature
  sensor bind and publish through these. A consumer finds the channel with
  `HwNode::channel_endpoint`.
- **`serve::thermal_sensor`** serves a `ThermalSensor` on its node's sensor
  channel for the life of the driver, as `serve::rtc` serves a clock chip.
- **`testkit`**, behind the `test-support` feature, is the kernel a
  supplier's host tests are answered through. `FakeKernel` keeps the kernel's
  rules: a grant counts only where it covers the record quoted, a call is in
  service until it is answered or retired, an ended peer cannot be watched,
  and a supplier that answers one call twice fails the test. `Records<R>`
  keeps what was recorded.

## Not a privileged path

The host adds no authority. It only resolves a driver's request to the grant
handle the kernel already minted and issues the syscall; a forged or another
task's handle resolves to nothing kernel-side and is refused. The up-front
capability check fails fast without a round trip — the kernel re-checks
regardless (§5.4).

## Fail-closed and nearly allocation-free

`no_std`, and the grant table is a fixed `MAX_GRANTS` array. The host
allocates the record a DMA carve's free goes through — the grant it was
carved under and the `DmaRelease` seam — made once and shared by every slab
carved, each holding a strong reference; and a firmware file a driver reads
whole (`read_firmware`), with one reply buffer for its chunks, each reserved
fallibly. A slab therefore reaches nothing of
the host that carved it: the host may be moved, borrowed mutably or dropped,
and the slab dropped on another thread, and its free still goes out once. A
missing capability, an unmappable request, a window no grant covers, an
over-long grant table, a release record the heap refuses, or a kernel refusal
returns an error — never a fabricated pointer or a panic (§2.9). A carve's slab
frees itself on drop through `dma_free`, so a running driver's footprint stays
bounded; a driver drops a slab only once its device can no longer reach it, and
one it cannot prove released is withheld (`DmaSlab::withhold`) and stays mapped
until the driver exits, when the kernel quarantines it (`LiveSpace::drop`).

## Firmware

`RtDriverHost::read_firmware(pin)` reads a file of the bundle the driver was
loaded from, a chunk at a time over the kernel's firmware endpoint, and holds
it to its `FirmwarePin`: an answer giving another file size, or a whole file
of another SHA-256, is refused `SignatureInvalid`, a short answer `BadMagic`.
A pin of no bytes or past `FIRMWARE_FILE_MAX` is refused before any call.
The store's refusals keep their meaning — `PermissionDenied` for a driver it
loaded with no firmware, `NotFound` for a file the bundle lacks — and any
other folds to `DeviceFault`, the mapping every service call the host makes
shares (`docs/src/drivers/host.md`).

## Testing seam

The syscalls (`resource_grants`, `mmio_map`, `mmio_unmap`, `dma_alloc`,
`irq_bind` / `irq_wait`, `ipc_call`, and `hw_emit_node`) live behind the
`GrantSyscalls`
trait, so the host's grant delivery decode, grant resolution, bus→CPU
translation, map-once caching, node publishing, and every fail-closed path are
unit-tested on the host without a kernel (§7). Production driver processes use
`RtGrantSyscalls`, which forwards to the matching `tairix_rt` wrappers — the
one syscall trap (§2.2). The trait is `unsafe` to implement: a mapping call
answers its base as a pointer the host builds windows, slabs and the shared
buffer from, so an implementation promises each is valid for the length asked
for, this process's alone, until it is handed back. The kernel's integer becomes
a pointer in `RtGrantSyscalls` alone; the tests' mock answers pointers into its
own buffers, so the miri stage interprets every window, slab and slice the host
forms under strict provenance.

## Stability

Tier: `experimental` (see the crate `README.md`).
