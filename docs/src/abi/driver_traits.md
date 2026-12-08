# Driver traits (`abi-v1`)

This page is the long-form ABI reference for the trait surface in
`lib/abi/src/driver/`. Source-level rustdoc is the authoritative
specification; this page is a guided index.

The driver framework's narrative documentation (lifecycle,
capability model, kinds) lives in
[Driver framework overview](../drivers/overview.md).

## Module layout

| Module                                | Purpose                                |
|---------------------------------------|----------------------------------------|
| [`tairix_abi::driver`]                | Shared types: host, handle, error, kind, manifest. |
| [`tairix_abi::driver::display`]       | `Display` trait + pixel-format types.  |
| [`tairix_abi::driver::filesystem`]    | `Filesystem` trait + mount flags.      |
| [`tairix_abi::driver::block`]         | `Block` trait + geometry.              |
| [`tairix_abi::driver::net`]           | `Net` trait + MAC address.             |
| [`tairix_abi::driver::input`]         | `Input` trait + event records.         |
| [`tairix_abi::driver::bus`]           | `Bus` trait + device records.          |
| [`tairix_abi::driver::rtc`]           | `Rtc` trait + the shared BCD codec.    |
| [`tairix_abi::driver::accelerator`]   | `Accelerator` trait + cipher-job types. |
| [`tairix_abi::driver::dmaengine`]     | `DmaEngine` / `DmaChannel` traits + the `dmaengine-v1` protocol. |
| [`tairix_abi::driver::mmio`]          | `RegisterWindow` + the `RegisterBlock` seam every register sequence is written over. |
| [`tairix_abi::driver::virtio_pci`]    | `VirtioPciBus` transport-provisioning seam. |
| [`tairix_abi::driver::virtio_mmio`]   | `VirtioMmioBus` transport-provisioning seam. |
| [`tairix_abi::driver::pci`]           | `PciBus` generic BAR / bus-master seam. |
| `tairix_abi::driver::msix`            | `MsixBus` MSI-X interrupt-routing seam. |
| `tairix_abi::driver::port_io`         | `PortIo` legacy port-I/O seam.         |
| `tairix_abi::driver::dma`             | `DmaHost` + owned DMA regions.         |
| `tairix_abi::driver::virtio`          | `VirtioHost` virtio host seam.         |
| `tairix_abi::driver::mailbox`         | `MailboxChannel` firmware property-mailbox seam. |
| `tairix_abi::driver::timing`          | `Delay` microsecond timed waits + `CompletionWait`, a wait for a device's completion interrupt. |
| `tairix_abi::driver::supply`          | `IoRail` / `PowerRail`, the firmware-switched supply rails discovery states on a node. |
| `tairix_abi::driver::register`        | The driver register-reply record.      |
| [`tairix_abi::driver::audio`]         | `Audio` trait + the PCM vocabulary.    |
| [`tairix_abi::driver::audio_channel`] | The `audiochan-v1` device channel.     |
| [`tairix_abi::driver::audio_ring`]    | The shared-memory PCM ring.            |
| [`tairix_abi::driver::net_channel`]   | The network device channel.            |
| [`tairix_abi::driver::net_ring`]      | The shared-memory frame ring.          |
| [`tairix_abi::driver::clock`]         | The `clock-v1` link protocol.          |
| [`tairix_abi::driver::codec`]         | `Codec` trait + the `codec-v1` link protocol. |
| [`tairix_abi::driver::encoder`]       | `Encoder` trait + the `encoder-v1` link protocol. |
| [`tairix_abi::driver::i2c`]           | `I2cPort` + the `i2c-v1` transaction protocol. |
| [`tairix_abi::driver::irqline`]       | The `irqline-v1` link protocol.        |

[`tairix_abi::driver`]: #shared-types
[`tairix_abi::driver::display`]: #display
[`tairix_abi::driver::filesystem`]: #filesystem
[`tairix_abi::driver::block`]: #block
[`tairix_abi::driver::net`]: #net
[`tairix_abi::driver::input`]: #input
[`tairix_abi::driver::bus`]: #bus
[`tairix_abi::driver::rtc`]: ../drivers/rtc.md
[`tairix_abi::driver::accelerator`]: ../drivers/accelerator.md
[`tairix_abi::driver::dmaengine`]: ../drivers/dma.md
[`tairix_abi::driver::mmio`]: #register-access
[`tairix_abi::driver::virtio_pci`]: #virtio-pci-provisioning
[`tairix_abi::driver::virtio_mmio`]: #virtio-mmio-provisioning
[`tairix_abi::driver::pci`]: #generic-pci-provisioning
[`tairix_abi::driver::audio`]: ../drivers/audio.md
[`tairix_abi::driver::audio_channel`]: ../drivers/audio.md
[`tairix_abi::driver::audio_ring`]: ../drivers/audio.md
[`tairix_abi::driver::net_channel`]: ../lib/netchan.md
[`tairix_abi::driver::net_ring`]: ../lib/netchan.md
[`tairix_abi::driver::clock`]: ../drivers/clock.md
[`tairix_abi::driver::codec`]: ../drivers/audio.md
[`tairix_abi::driver::encoder`]: ../lib/encoder.md
[`tairix_abi::driver::i2c`]: ../lib/i2cbus.md
[`tairix_abi::driver::irqline`]: ../drivers/irq.md

## Shared types

### DriverHost

`trait DriverHost` — the host-supplied environment passed to a
driver's `register` entry point.

| Method                              | Capability gate                       |
|-------------------------------------|---------------------------------------|
| `has_capability(cap)`               | None (pure query of load-time grant). |
| `kind()`                            | None.                                 |
| `mmio_mapper()`                     | None (mapper enforces `CAP_MMIO_MAP` per map). |
| `dma_host()`                        | None (host enforces `CAP_MEM_DMA` per alloc). |
| `mailbox()`                         | None (host enforces the doorbell/buffer gate). |
| `emit_node(node)`                   | None at the call site (host gates tree mutation). |

The trait deliberately exposes only what the driver needs to learn
about its own load-time grant and to reach the host facilities its
matched node was granted. Audit, logging, and IPC channels live in the
userland driver host. Every accessor that returns `Option`/`Result`
reports an *absent* facility as `None` / `DriverError::Unsupported` and
never as a synthesised handle, so a bus driver fails closed when a
facility it needs is not wired (`AGENTS.md` §18.4 / §5.4).

`dma_host(&self) -> Option<&dyn DmaHost>` is the **bus-neutral**
DMA-allocation accessor, a sibling of `mmio_mapper()`. A non-virtio bus
driver — e.g. the floor xHCI bring-up staging device-context and ring
memory — allocates a `DmaSlab` through it without reaching through the
virtio-shaped `VirtioHost`. The allocation contract lives once in
`trait DmaHost { fn alloc_dma_zeroed(&self, size) -> Result<DmaSlab,
DriverError>; fn device_quiesced(&self); }`; `VirtioHost: DmaHost` extends
it, so a virtio host is also a DMA host and the contract is never duplicated
(`AGENTS.md` §2.2). A driver calls `device_quiesced` once its bring-up has
confirmed the device can no longer reach memory an earlier instance gave it
(a completed reset, a stopped engine); the user-space host forwards it to the
`dma_quiesced` syscall, which releases that memory from the kernel's DMA
quarantine, and an in-kernel host or a test double has nothing to release.
It is best effort: a refused or missing declaration only leaves the memory
held.

A driver frees DMA memory only once its device can no longer reach it. Every
device type that owns DMA memory, when it is dropped — whatever path drops
it, a serve loop's early return included — either stops or resets its device,
or, where nothing short of a reset could prove the memory released (an EMMC2
controller that never confirmed its line reset, a firmware mailbox still owed
a reply), withholds it: `DmaSlab::withhold` makes the slab's drop tell its
pool `SlabEnd::Withheld`, and the pool frees nothing, so the region stays
mapped until the driver exits and the kernel quarantines it. A request a device leaves unanswered is failed
to its caller, but the buffers it named stay the device's until the device
hands them back; a request queue carrying one batch of requests at a time
(`tairix_virtio::RequestQueue`) publishes nothing over them until then.

`mailbox(&self) -> Option<&dyn MailboxChannel>` is the board-neutral
firmware property-mailbox seam. A bus driver whose bring-up needs the
platform firmware (the BCM2711 VideoCore reload of the VL805 USB
controller firmware) marshals 32-word property messages
(`MAILBOX_PROPERTY_WORDS`) through it; the doorbell window, the
DMA-backed property buffer, and the bus-address translation stay behind
the host and the device's own `lib/vcmailbox` crate (`AGENTS.md` §2.20),
so the generic framework above it never names a board.

`emit_node(&self, node: HwNode) -> Result<(), DriverError>` lets a bus
driver publish a *discovered child* node into the hardware tree
(`AGENTS.md` §18.1): the enumerated device, carrying the `HwResource`
grant **requests** (register window + DMA region) the matched downstream
driver will receive. The §18.3 match/autoload path then sees a bindable
node like any other discovered device, and the driver requests only what
its enumeration found — no ambient authority (`AGENTS.md` §4).

For a **user-space** bus driver this is no longer a no-op default: the
rt-backed host `tairix_drvrt::RtDriverHost` forwards `emit_node` to the
`hw_emit_node` syscall (no. 37, gated on `CAP_HW_EMIT`). The kernel admits
the published node only when every `HwResource` it requests is covered by
one of the calling driver's own minted grants (`HwResource::covers`), so an
emitted child can never carry more authority than its emitter — the security
spine of recursive, user-space discovery (`AGENTS.md` §4 / §18.3, see
[Syscalls](../architecture/syscalls.md)). The kernel also **owns the node's
identity**: a driver leaves the node's `id`/`parent` unassigned, and on
publish the kernel assigns an id no node has held before in this boot and
sets the parent to the emitter's own matched node (resolved kernel-side from
the calling task), so a driver can neither forge its tree position nor collide
with a node id, and an id names one device for the whole boot (`AGENTS.md` §4
/ §5.4 — identity is kernel-provided, never caller-supplied). A task with no matched node may publish nothing. A refused
publish surfaces as `DriverError::PermissionDenied`; the in-kernel floor host
still attaches the node to the boot tree directly.

Discovery alone may state that the kernel drives a device itself
(`HwProperty::KernelDriven`): a generic ECAM PCI host, whose functions'
configuration space the kernel owns, or an interrupt controller or interrupt
translation service, whose registers route any device's interrupts anywhere.
Such a node, like a translation unit, is never a load target, its resources
are never a grant, and a published node stating it is refused.

These four facility accessors each carry a default body reporting the
facility absent, and the public `register` entry point is unchanged. They are the host surface the **autoloaded
user-space bus-driver chain** consumes (see below).

#### The recursive user-space bus-driver chain

The Pi 4 USB-keyboard path is **not** a bootstrap-floor driver. The §18.6
floor is storage-only (virtio-blk + EMMC2 — the path that must be up before
`/System/Drivers/` is readable); a PCIe/USB/HID stack sits *above* the floor
and so is discovered and autoloaded into user space (`AGENTS.md` §18.5), each
link its own signed `/System/Drivers/` bundle. There is no compiled-in
in-kernel scaffold (the former one was deleted at `plans/PI.md` P10 D5d).

The chain is sequenced not by a kernel catalogue but by the hardware tree
itself: each driver `register()`s reactively against the node the previous
driver published, and grows the tree with `emit_node()` so the next driver
autoloads. It is split across **four** autoloaded crates, each strictly its
own device, with no driver naming another (`AGENTS.md` §8 / §17.4 / §2.22),
all talking to the kernel solely through this `DriverHost` contract (no
`kernel/*` dependency — `AGENTS.md` §17.4) and consuming `mmio_mapper()`
(map the discovered register window), `dma_host()` (stage controller DMA),
`mailbox()` (firmware reload), and `emit_node()` (publish the enumerated
child), each free of ambient authority:

* **`drivers/bus/pcie_brcm`** binds the `brcm,bcm2711-pcie` node, trains the
  link, enumerates the VL805, assigns its BAR, and emits the VL805 PCI node.
  The BCM2711 bring-up logic is co-located **in that driver crate** (a
  host-testable `lib` target), not a `lib/*` device-support crate, since it
  has no charter-legal non-driver consumer (`AGENTS.md` §2.22).
* **`drivers/bus/mailbox/vcmailbox`** serves the `VideoCore` mailbox; the
  property-message layout lives in the genuinely-shared `lib/vcmailbox`
  (its other consumer is the aarch64 framebuffer boot console, so it stays
  in `lib/*` — `AGENTS.md` §2.22).
* **`drivers/bus/usb/vl805`** binds the VL805 PCI node, reloads its firmware
  over `mailbox()`, and emits the `usb,xhci` controller node forwarding the
  BAR + DMA grants. The VL805 firmware policy is co-located in that driver
  crate's `lib` target (`AGENTS.md` §2.22); the board-neutral xHCI protocol
  it builds on is the shared `lib/usb` / `drivers/bus/usb/xhci`.
* **`drivers/bus/usb/xhci`** binds the `usb,xhci` node, brings the
  controller up, enumerates its devices, and publishes one node per
  interface; **`drivers/input/usb_hid`** serves each HID interface.

The board-specific PCIe half is `tairix_drv_bus_pcie_brcm::wiring`: it reads
the controller register window + the inbound/outbound address windows off the
discovered `brcm,bcm2711-pcie` `HwNode` (`pcie_bringup_from_resources`, never
a compiled-in board constant — `AGENTS.md` §18.1), maps the window
(`mmio_mapper()`), trains the link, and `emit_node()`s the VL805 PCI node,
failing closed (`DriverError::NotFound`) on an incomplete node. QEMU models no
Pi PCIe link timing, so its host tests (in the driver crate's `lib` target)
prove the composition up to the root-port / link-up check; the live link
training is the on-metal acceptance item.

The board-neutral USB half is the landed
`tairix_drv_bus_usb::wiring::bring_up_boot_input`: it maps the controller
BAR (`mmio_mapper()`), carves the device-shared DMA region (`dma_host()`
— a USB host controller is not virtio, so it uses the bus-neutral DMA
seam, not a `VirtioHost`), brings the controller up, enumerates the boot
device, augments the enumerated HID `HwNode` with its xHCI-BAR
(`HwResource::mmio`) and DMA (`HwResource::dma`) grant *requests* — exactly
what the matched user-space host-controller driver receives, no more
(`AGENTS.md` §4) — and `emit_node()`s it. QEMU models no Pi USB
controller, so its host tests prove the composition and its fail-closed
paths up to the controller hand-off; the live enumerate→emit path is the
on-metal acceptance item.

The owned `DmaSlab`, `PoolId`, `SlabEnd`, and `SlabFreeFn` types backing the DMA
seams live in `tairix_abi::driver::dma`; `drivers/bus/virtio` re-exports
them.

### DriverHandle

`#[repr(transparent)] struct DriverHandle(u64)`. Issued by the host
to every successfully-loaded driver. The all-zero value is reserved
(`DriverHandle::NONE`) and rejected by
`DriverHandle::from_raw`.

### DriverKind

`#[repr(u8)] enum DriverKind { UserSpace = 0, InKernel = 1 }`.
`InKernel` requires `CAP_DRV_KERNEL` in addition to the universal
`CAP_DRV_LOAD`.

### DriverError

`#[repr(i32)] #[non_exhaustive] enum DriverError`, one variant per failure
path the trait surface can produce. Numeric values are dense from 1, disjoint
from [`tairix_abi::Errno`](../lib/abi.md), and freeze on the first release;
use `DriverError::as_errno` when bridging into a syscall result.

Each *distinguishable* refusal carries its own value, so no consumer has to
infer which one was meant from the call site it came through. On the
filesystem surface that means a taken name is `AlreadyExists`, a populated
directory is `DirectoryNotEmpty`, and a move that would make a directory its
own descendant is `DirectoryCycle`; `Busy` is reserved for the retryable
transient it documents. Memory the host or the driver cannot have is
`OutOfMemory`, never `LengthOutOfRange` or `DeviceFault`, so a machine short
of memory never reads as a broken device: every host's DMA allocation
returns it on exhaustion, and `tairix_virtio` maps a host's refusal through
`VirtioError::host_refused`. The generated C view names every value
(`TAIRIX_DRIVER_ERROR_*`), and a table test pins the numbering dense so a new
variant cannot be dropped from it.

### DriverManifest

`#[repr(C)] struct DriverManifest`. The signed prefix of a driver
module's `rxe` manifest. Wire encoding mirrors
[`tairix_abi::ManifestHeader`](../lib/abi.md) so a single verifier
serves both surfaces. Encoded length is `DriverManifest::WIRE_LEN`
bytes; the signature byte range is the tail of that buffer
(`DriverManifest::signed_range()` returns everything *before* the
signature). The body that follows the header is the requested
capability list (`capability_count` little-endian `u16` ids) followed
by the driver's bind table (`bind_key_count`
[`DriverBindKey`](#driverbindkey) records) and then the opaque payload
(the program image for a `kind = UserSpace` driver, empty for an
in-kernel one). All three — capability list, bind table, *and* payload —
are covered by the signature, so a spawned driver's program is
authenticated and cannot be substituted after signing (`AGENTS.md` §8 /
§2.17).

`DriverManifest::from_bytes` rejects:

* short buffers (`DriverError::BufferTooSmall`),
* wrong magic (`DriverError::BadMagic`),
* unsupported ABI versions (`DriverError::AbiVersionUnsupported`),
* oversize capability or bind-key counts
  (`DriverError::LengthOutOfRange`),
* unknown `kind` byte (`DriverError::OutOfRange`).

### DriverBindKey

`#[repr(C)] struct DriverBindKey`. One entry of a driver manifest's
bind table (`AGENTS.md` §18.3): a hardware-tree
`tairix_abi::hwtree::HwMatchKey` plus the manifest-declared
bind `priority`. The device manager matches each hardware-tree node's
keys against every driver's bind table; when more than one driver
matches the same node, the higher matched `priority` binds, and an
unbroken tie is a packaging defect refused deterministically. Encoded
length is `DriverBindKey::WIRE_LEN` (80) bytes; a manifest may declare
at most `DRIVER_MANIFEST_MAX_BIND_KEYS` (16) entries — a validation
bound, not a capacity (`AGENTS.md` §24.4).

`DriverBindKey::from_bytes` rejects short buffers
(`DriverError::BufferTooSmall`), a non-zero reserved field
(`DriverError::BadMagic`), an unknown match-key kind
(`DriverError::OutOfRange`), and an out-of-bounds `compatible` length
(`DriverError::LengthOutOfRange`); `decode_bind_keys` is the single
shared decoder for the whole table.

### DriverRegisterReply

`#[repr(C)] struct DriverRegisterReply` (`driver::register`). The
outcome of a spawned driver process's `register()` entry, reported to
the driver host over IPC (`PLAN.md` Stage 4.HW): `status` is
`DRIVER_REGISTER_STATUS_OK` (0) or the `DriverError::as_i32` code the
driver reported, and `handle` carries the driver-reported handle's raw
value exactly when `status` is OK. Encoded length is
`DriverRegisterReply::WIRE_LEN` (24) bytes. The record is
informational only — the host mints its own unforgeable
[`DriverHandle`](#driverhandle) on success, so a forged reply widens no
authority.

`DriverRegisterReply::from_bytes` rejects short buffers, wrong magic /
non-zero reserved words, unsupported ABI versions, unknown `status`
codes, and a `status`/`handle` pair that is inconsistent (a success
with the zero sentinel handle, or a failure carrying a handle) — the
whole record is refused on any failure (fail closed). The spawned
driver builds the record with `registered(handle)` / `failed(error)`
and sends it with the `tairix-rt` `ipc_send` wrapper to the reply
endpoint id its host handed it through its startup arguments
(`tairix_rt::arg`).

## Display

`trait Display`: an output, and the buffers its device reads, which the
driver allocates and a presenter fills. Every method is gated by the
driver handle. Methods:

| Method                  | Returns                                | Default                |
|-------------------------|----------------------------------------|------------------------|
| `output()`              | `Option<DisplayMode>`                  | —                      |
| `service_events()`      | `Result<Serviced, DriverError>`        | Reports nothing.       |
| `requests_take_wakes()` | `bool`                                 | `false`.               |
| `abandon_queued()`      | `()`                                   | Does nothing.          |
| `memory()`              | `DisplayMemory`                        | `DisplayMemory::NONE`. |
| `frame_count()`         | `u32`                                  | —                      |
| `alloc_buffer(w, h)`    | `Result<AllocatedBuffer, DriverError>` | —                      |
| `free_buffer(id)`       | `Result<(), DriverError>`              | —                      |
| `present(id, damage)`   | `Result<Presented, DriverError>`       | —                      |
| `released(surface)`     | `()`                                   | Does nothing.          |
| `set_power(power)`      | `Result<(), DriverError>`              | `Unsupported`.         |
| `as_accelerated()`      | `Option<&mut dyn AcceleratedDisplay>`  | `None`.                |
| `hardware_cursor()`     | `Option<&mut dyn HardwareCursor>`      | `None`.                |

`DisplayMode` carries `width_px`, `height_px`, `stride_bytes`, and a
`DisplayFormat` (`Rgba8888` or `Bgra8888`). `output` is `None` while no sink
is connected, and moves only across `service_events`, which the service loop
calls when one of the display's event sources fired, and after every call that
drove the display — a request, a lease's release, an expired present — where
`requests_take_wakes` says such a call can take such a wake.

`alloc_buffer` returns a zeroed buffer in memory the device reads — its
`BufferId`, the shared region holding it, and its stride — within a budget
the driver derives from that memory; `free_buffer` releases one once the
device no longer reads it. A presenter rotates through `frame_count`
output-sized buffers, and `present` shows one of them, naming the one to
`MAX_DAMAGE_RECTS` disjoint rectangles that changed. It answers `Shown`, or
`Queued` when the device takes the buffer at its next frame start: the buffer
it replaces is read until `service_events` reports the latch, and a present
meanwhile is `Busy`. `abandon_queued` stops that wait when the hosting loop
gave up on a latch at its deadline.

`set_power` takes a `DisplayPower` (`On` or `Off`); the surface keeps its
pixels while off. `released` tells the display that the lease its buffers were
presented under ended, and whether the seat went to its text console or to
another presenter (`ReleaseSurface`): the display shows the console's surface
or nothing, never the outgoing presenter's last frame.

`AcceleratedDisplay` composites a stack of layers in hardware:
`accel_caps()` bounds each stack (`AccelCaps`), and `present_layers(layers)`
shows one over opaque black, an empty one the black alone with the cursor
plane over it — refused `LengthOutOfRange` or `Unsupported` past the caps, and
`OutOfRange` for a stack within them an output cannot composite at once, with
nothing on screen moved. `HardwareCursor` draws the pointer on a cursor plane:
`cursor_caps()`, `set_cursor(id, hot_x, hot_y)`, `move_cursor(x, y)` and
`hide_cursor()`.

## Filesystem

`trait Filesystem`. Methods:

| Method         | Capability gate                                      |
|----------------|------------------------------------------------------|
| `mount(src, flags)` | `CAP_FS_MOUNT` (plus driver handle).            |
| `unmount()`         | `CAP_FS_MOUNT` (plus driver handle).            |

`MountFlags` is a checked bitmap of `READ_ONLY` and `NOEXEC`. The boot
layout sets `NOEXEC` on the writable `/System/Logs` and `/System/Settings`,
and every runtime volume under `/Storage` is attached with it.

`Filesystem` carries only mount/unmount and a `DriverHandle`, so it
cannot perform path I/O. The read surface the VFS uses to delegate
path resolution to a driver is therefore a **separate versioned
trait**, `FilesystemRead`, not an added method on the frozen one
(`AGENTS.md` §2.4 / §9 — same discipline as the `PortIo8` split):

| Method                            | Capability gate                       |
|-----------------------------------|---------------------------------------|
| `root()`                          | Driver handle.                        |
| `name_matching()`                 | Driver handle.                        |
| `node_identity()`                 | Driver handle.                        |
| `node_info(node)`                 | Driver handle.                        |
| `lookup(dir, name)`               | Driver handle.                        |
| `parent(dir)`                     | Driver handle.                        |
| `read_at(file, offset, &mut)`     | Driver handle.                        |
| `read_link(link, &mut)`           | Driver handle.                        |
| `seek_region(file, offset, region)` | Driver handle.                      |
| `read_dir(dir, cursor, after, visit)` | Driver handle.                    |
| `pin(node)`                       | Driver handle.                        |
| `unpin(pinned)`                   | Driver handle.                        |
| `release_pins()`                  | Driver handle.                        |
| `relieve()`                       | Host only, on a pressure change.      |

The surface is allocation-free: a `NodeId` is an opaque,
implementation-minted token (`NodeId::NONE` is reserved), `NodeInfo`
reports `{ kind, nlink, ino, size, allocated, times, content_gen }` —
`ino` being the node's number as `stat` reports it and `FileId::node`
carries (an inode, a record address, an entry's location), equal on every
format to the raw value of the id lookups and listings answer;
`allocated` the bytes of on-disk storage the node's data really
occupies, from the format's own allocation tracking (ext4 `i_blocks`, the
clusters a FAT file's size needs or a FAT directory's chain, ARXFS mapped
extents); and `content_gen` the version of the node's data, which the volume
never hands out twice (`NodeInfo::NO_CONTENT_GEN`, `0`, where the format keeps
none: ext4, FAT32, ADFS, AmigaDOS, ISO 9660 and UDF).

`parent(dir)` answers the directory holding `dir`'s name, its `..` as the
format records it; the root answers itself, a removed directory is
`NotFound`, and a non-directory `Unsupported`.

`name_matching` and `node_identity` are declarations only the format can
make, so neither has a default. `node_identity` says how long a node keeps
its id: `Stable` for as long as the node keeps its name, a pin changing
nothing (ARXFS, ext4, UDF, ISO 9660, AmigaDOS), and `ContentDerived` where a write, a
truncate, a rename, a pin or the last unpin may change it: FAT32 and ADFS
report a pinned node under a token, and ADFS names any other object by where
its data lies. The cache in front of every mounted volume keeps no lookup or
listing on the second kind, so a read after a write is never answered for
the id the write replaced.

`pin(node)` holds a node and answers the id that names it until the matching
`unpin`: through renames of it and its ancestors, writes, truncates and the
loss of its last name, and no other node is given that id while it is held.
Holds count, every hold of one node answers the same id, and while a node is
held every id the driver reports for it — a lookup, a listing, `parent`, the
root — is that one. A held node that loses its last name keeps its data and
still takes byte reads and writes, truncates, `node_info` (with `nlink` 0),
and security and attribute changes; a held directory that loses its name
takes no entries and lists nothing. `unpin` answers `Unpinned::Held` while
other holds remain, `Released` for a node that keeps a name, and `Freed` when
it was the last hold of a nameless node, which it frees. `release_pins` lets
every hold go, completing each deferred deletion, before a forced detach.
`relieve` gives back what a driver holds only to make later calls cheaper,
as far as the memory pressure in force asks: the served-filesystem host calls
it when its process is told the band changed, and no in-kernel driver holds
such state. It changes nothing the volume says. A
node no name and no hold reaches is `NotFound` to every call. Each format's
holds are listed in the [overview](../filesystem/overview.md#held-nodes).

`read_dir` hands a visitor the directory's entries in order, each a
`DirEntry { node, info, next_cursor }` with its name borrowed from the
driver, until the visitor answers `DirVisit::Stop` or the directory ends.
One call reads each directory block it crosses once. The entry carries the
child's full `NodeInfo`, so a listing consumer never re-resolves a child by
path to learn its kind or sizes.

- `cursor` is an opaque resume token, the `getdents` `d_off` model: `0`
  starts, and each entry's `next_cursor` resumes after it. `after` is the name
  of the entry the cursor came from, empty at the start; a format whose
  entries shift when others are added or removed resumes from it.
- A listing may span calls between which the directory changes, and keeps the
  POSIX stream contract across them: an entry present throughout is handed
  over exactly once. ARXFS and FAT cursors are slot positions, which never
  move while occupied; a linear ext4 directory's is a record offset, resumed
  at the first record at or past it, while a hash-indexed one, whose records
  move as leaves split, lists in `(hash, name)` order and resumes after
  `after`; ADFS, whose directories are sorted arrays, resumes after `after` by
  binary search once any insertion or removal has run, which its cursor's
  generation shows.
- A token is confined to the directory it is applied to: stale or forged, it
  never reads outside that directory, and a corrupt directory still ends —
  FAT bounds a chain walk by the volume's cluster count and a directory walk
  by the format's 65,536 entries.
Implementations expose raw structural access only and make **no**
permission decisions — the VFS authorises every traversal against the
§5.3 model before calling here (`AGENTS.md` §5.4). The first
implementation is the [FAT32 driver](../filesystem/fat32.md).

The mutating surface is a second separate versioned trait,
`FilesystemWrite`, again additive rather than a widening of the frozen
`Filesystem` or of `FilesystemRead` (`AGENTS.md` §2.4 / §9):

| Method                                | Capability gate                   |
|---------------------------------------|-----------------------------------|
| `create(dir, name, kind, record)`     | Driver handle (writable mount).   |
| `create_link(dir, name, target, record)` | Driver handle (writable mount). |
| `link(dir, name, node)`               | Driver handle (writable mount).   |
| `write_at(file, offset, data)`        | Driver handle (writable mount).   |
| `write_all(file, offset, data)`       | Driver handle (writable mount).   |
| `truncate(file, size)`                | Driver handle (writable mount).   |
| `punch(file, offset, len)`            | Driver handle (writable mount).   |
| `remove(dir, name)`                   | Driver handle (writable mount).   |
| `rename(src_dir, src_name, dst_dir, dst_name)` | Driver handle (writable mount). |
| `set_times(node, change)`             | Driver handle (writable mount).   |
| `flush()`                             | Driver handle.                    |

A name mutation — `create`, `create_link`, `link`, `remove`, `rename` —
changes a directory's entries and takes a `(dir, name)` pair. A byte write
— `write_at`, `write_all`, `truncate`, `punch` — takes the node it
changes. A pinned id is valid for a byte write until its last `unpin`; an id
a lookup answered for an unheld node only until the next name mutation in its
directory, and on a `ContentDerived` format until the next mutation of the
node, so the VFS resolves the name and writes under one hold of the driver's
lock. A held node that loses its last name — a removal, or a rename replacing
it — is kept, and `link` refuses it with `NotFound`. As on the read side,
the driver makes no permission decision; the VFS authorises the write
against the §5.3 template (and refuses a write to a `READ_ONLY` mount)
before delegating (`AGENTS.md` §5.4). The first implementation is the
read/write [FAT32 driver](../filesystem/fat32.md).

`set_times` changes a node's access and modification times as a
`TimesChange` asks — kept, stamped now as a write stamps, or set to an
instant — stamps its change time where the format keeps one, and answers
`TimesKept`. Each format declares every time it keeps as a `StampField`, the
ticks of a counter from an epoch, and holds an instant through the one
`StampField::fit`: exactly, or under `nearest` as the nearest it holds,
`OutOfRange` otherwise, before anything changes. A time the format keeps none
of takes a now as nothing and refuses an instant unless the nearest is asked
(`unkept_stamp`); a format keeping one stamp for every time keeps an access
time only as that stamp (`kept_as_stamp`).

Every mountable driver also implements a third separate versioned trait,
`FilesystemSecurity`, and the VFS judges each node against the §5.3 record
it reports:

| Method                         | Capability gate                   |
|--------------------------------|-----------------------------------|
| `security(node)`               | Driver handle.                    |
| `set_security(node, record)`   | Driver handle (writable mount).   |

`security` returns a `NodeSecurity { mode, uid, gid, required_cap, acl }`
record, where `acl` is up to `MAX_ACL_ENTRIES` (eight) grant-only
`SecurityAcl { subject, perms }` entries (`subject` is a
`SecuritySubject::User | Group`, `perms` an `rwx` triad). Like the other
surfaces the driver only *reports and stores* the record and makes no
decision; the VFS translates it into its policy metadata and applies the
§5.3 model (`AGENTS.md` §5.4).

A create hands the driver the whole record the node is born with in the
creating call, so there is no second step to undo: the VFS gives it the
creator's identity, the mode the create asked for less the creating
process's umask (`0o777` for a link) and, in a setgid directory, that
directory's group. What a format can store differs; a record it cannot store is ignored at creation,
and a `set_security` it cannot store reaches the caller as `NotSupported`:

- the native [`arxfs` driver](../filesystem/arxfs.md) stores the whole
  record;
- the [`ext4` driver](../filesystem/ext4.md) reports each inode's owner,
  group, mode and POSIX ACL grants, records a creator's owner, group and
  mode, and refuses a `set_security` it could not store whole;
- the [UDF driver](../filesystem/udf.md) records a creator's owner, group
  and permissions in the file entry;
- the [FAT32 driver](../filesystem/fat32.md) reports one fixed record per
  kind and keeps no owner, so a create's record is ignored and
  `set_security` is refused; mounted removable media take the storage-group
  identity map instead.

A node's four §21 timestamps travel **in `NodeInfo`** — the `times:
NodeTimes { created, modified, accessed, changed }` field the read
surface fills in the *same* structural read as `kind`/`size`, so a caller
never pays a second inode read (nor a second on-disk walk) to learn a
node's times, and every `read_dir` entry carries them for free. Each
field is a 64-bit-native `Time64` (signed seconds plus nanoseconds), so
absolute time is never a seconds-only scalar and the full pre-1970 /
post-2038 range round-trips without truncation. A stamp the backing
format does not keep is `Time64::UNIX_EPOCH` (never a fabricated wall
time): the native [`arxfs` driver](../filesystem/arxfs.md) deliberately
does **not** track access time, so its `times.accessed` is always the
epoch, while [`ext4`](../filesystem/ext4.md) reports the real
`i_atime`/`i_ctime`/`i_mtime`/`i_crtime` its inodes store, and FAT — which
holds stamps only in the parent's directory record — reads a file's from
the entry its id locates and a directory's from its entry in the parent its
`..` names. There is no separate
`FilesystemTimestamps` trait: folding the times into `NodeInfo` removed
both it and the old separate `DirEntry.modified` stamp (`AGENTS.md` §2.2).

A driver takes the time it stamps from `VolumeHost::wall_time`, the
kernel wall clock as seen through the host every mounted driver is handed
by `set_volume_host`. The host gives a time only once a source has set the
clock and while its reading is plausible (`is_plausible_wall_time`). A
stamp outlives the boot and carries no provenance, so the system records no
time rather than one it cannot vouch for. Until the clock is set, and on a
volume with no host, as when an image is formatted, every stamp an
operation takes is the format's own "no stamp" spelling. It reads back as
`Time64::UNIX_EPOCH`, which `stat` shows as `-`, and the next operation
after the clock is set stamps a real time. Each format converts the time to
its own fields within a declared precision and range. An instant outside
that range is recorded as no stamp, never clamped or wrapped.

Every mountable driver additionally implements a separate versioned
whole-volume statistics trait, `FilesystemStats`, alongside (never a
widening of) the others (`AGENTS.md` §2.4 / §9):

| Method    | Capability gate    |
|-----------|--------------------|
| `stats()` | Driver handle.     |

`stats` returns a `VolumeStats { block_size, in_reserve, total_blocks,
free_blocks, avail_blocks, files, files_free }` record: whole blocks of the
unit the mounted format actually allocates in, with every count 64-bit
(`AGENTS.md` §26.6 — a volume may exceed what 32 bits hold).
`avail_blocks` is the portion of `free_blocks` an ordinary data
allocation may consume (a format that withholds a reserve — arxfs's,
`filesystem/arxfs-spec.md` §6 — reports the smaller number), so
`avail_blocks ≤ free_blocks ≤ total_blocks` always holds and consumers are
never promised space the driver would refuse. `in_reserve` says the volume
is down to that reserve, so an ordinary write may be refused; a format that
keeps none always reports `false`. `files`/`files_free` report a
fixed inode table's capacity; a format that allocates inodes dynamically
(arxfs) carries the honest `0`/`0` "untracked" pair, never a fabricated
total. The report is a read of the driver's own accounting, never a
device walk, and it feeds the mount snapshot the System Information
API's `MOUNT_LIST` rows carry (so `df` renders it without a `/proc`).
The first implementation is the native
[`arxfs` driver](../filesystem/arxfs.md).

Every mountable driver also implements a separate versioned trait for the
volume's title, `FilesystemLabel`:

| Method             | Capability gate                 |
|--------------------|---------------------------------|
| `label()`          | Driver handle.                  |
| `set_label(title)` | Driver handle (writable mount). |

A `VolumeTitle` is the label the format records, as text: at most
`VOLUME_TITLE_MAX` (252) bytes of UTF-8 with no control character, the
longest title any format records — UDF's logical volume identifier of 126
eight-bit characters of up to two bytes each. Both methods default to
`Unsupported`, the answer of a driver that serves no title — the archive
driver — and a wrapper forwards both. ADFS, AmigaDOS, ARXFS, ext4, FAT32,
ISO 9660 and UDF serve theirs, though an encrypted ARXFS volume keeps none,
its title being plaintext. ISO 9660 rewrites its label in place, apart from
the files it never writes, where its medium takes writes — every descriptor
recording one, in every descriptor set the image carries — and offers that
it does (`ServeOffer::title_apart`). A volume taking
no writes refuses a title `ReadOnly`, one longer than the format stores is
refused `LengthOutOfRange`, one carrying a character it cannot store
`OutOfRange`, and one the format has no room for `NoSpace`; a stored title is
published with the next `flush`. A refusal writes nothing, and a retitle that
fails part-way leaves the volume refusing writes, damaged. The driver decides
nothing: who may retitle a volume is the kernel's
([Storage namespaces](../filesystem/drives.md) §8).

## Block

`trait Block`. Methods:

| Method                  | Capability gate         |
|-------------------------|-------------------------|
| `geometry()`            | Driver handle.          |
| `read_blocks(lba, &mut)`| Driver handle.          |
| `write_blocks(lba, &)`  | Driver handle.          |

Buffer sizes must be a positive integer multiple of
`geometry()?.block_size`; LBA ranges are bounds-checked against
`geometry()?.block_count`.

## Net

`trait Net`. Methods:

| Method                                  | Capability gate              |
|-----------------------------------------|------------------------------|
| `device_facts()`                        | Driver handle.               |
| `service(&mut rings)`                   | `CAP_NET_RAW` (plus handle). |
| `set_multicast_groups(&[MacAddress])`   | `CAP_NET_RAW` (plus handle). |
| `set_completion_interrupts(bool)`       | `CAP_NET_RAW` (plus handle). |
| `ack_interrupt()`                       | Driver handle.               |

Frame I/O is the shared-memory frame-ring transport
(`tairix_abi::driver::net_ring`): `service` drains the stack-owned TX
ring into the device and harvests delivered frames into the RX ring
(see [Network drivers](../drivers/network.md)).

`set_completion_interrupts` masks and unmasks the device's **data-path
completion** sources — receive-done and transmit-done — and is the half of a
poll-to-budget cycle that stops an interrupt storm: a DMA engine's status
latches a *level* condition, so `ack_interrupt` alone re-latches while frames
are undrained. Link and configuration-change sources stay live throughout, or
a cable pulled mid-flood would go unnoticed. The default is `Ok(())` for a
device with no maskable source (an in-process mock, a self-clearing
transport).

## Input

`trait Input`. One method:

| Method            | Capability gate    |
|-------------------|--------------------|
| `poll(&mut)`      | Driver handle.     |

Event records are `InputEvent { kind, reserved0, code, value }`;
`InputEventKind` is `Key`, `Pointer`, or `Scroll`.

Legacy x86 input controllers are byte-addressed, so the
`tairix_abi::driver::port_io` module ships an 8-bit port-access seam,
`trait PortIo8 { read8, write8 }`, alongside the existing 32-bit
`PortIo` (which is reserved for PCI mechanism #1 configuration access).
`PortIo` is frozen, so per
`AGENTS.md` §2.4 the byte width is a separate versioned trait rather
than an added method. A driver names `PortIo8` without depending on an
architecture port; the x86_64 port supplies the only real
implementation (`AGENTS.md` §17.2 / §17.4). See
[Input drivers](../drivers/input.md).

Those two seams serve drivers the kernel hosts in-tree. A driver
autoloaded into **user space** reaches the port space through the
capability-gated `port_read` / `port_write` traps instead, which take an
unforgeable device-resource grant handle rather than a bare port number:
the kernel resolves it against the calling task, confirms it names a
`HwResourceKind::Port` range, and confirms the whole
`port .. port + width` transfer lies inside it before issuing anything.
Unbounded port I/O is privilege escalation — the ports a machine exposes
include the interrupt controller, the DMA controller, and the reset line
— so a driver addresses exactly the range its matched node requested and
nothing else (`AGENTS.md` §4, §5.4).

The traps are gated on `CAP_MMIO_MAP`, the authority a port resource
already requires, so no capability was added (`AGENTS.md` §5.2). The
transfer width is `PortWidth` (1, 2, or 4 bytes) and is validated, not
trusted: a wider access than the grant covers would reach a neighbouring
device's registers. A value crossing the boundary is narrowed to its
width once, into a `PortValue`, so the width and the value cannot
disagree below that point. Only the x86 family installs a producer;
every other port fails both traps closed with `NotImplemented`.

## Bus

`trait Bus`. One method:

| Method                | Capability gate     |
|-----------------------|---------------------|
| `enumerate(&mut)`     | Driver handle.      |

`BusDevice` carries `vendor`, `device`, `class`, and bus-local
`address`.

## Register access

A driver's register sequence is written over `RegisterBlock`: `read32`,
`write32` and `block_len`, all through `&self`, since an access changes the
device rather than the caller. The kernel-minted `RegisterWindow` implements
it on metal; a host test implements it over a register-level model that keeps
its state behind interior mutability.

## Virtio-PCI provisioning

`trait VirtioPciBus: Bus`. The boot-time PCI walk that turns a modern
virtio device's vendor-specific capabilities into kernel-mapped
register windows lives in ring 0, but ring 0 may not name a concrete
`drivers/bus/*` type (`AGENTS.md` §8). This trait is the frozen seam
that lets it call into the PCI driver through `&dyn VirtioPciBus`:

| Method                                       | Capability gate                       |
|----------------------------------------------|---------------------------------------|
| `map_virtio_window(bdf, cfg_type, mapper)`   | `CAP_MMIO_MAP` (enforced by `mapper`). |
| `notify_off_multiplier(bdf)`                 | Driver handle.                        |
| `virtio_shared_memory(bdf, out)`             | Driver handle.                        |

The `VIRTIO_PCI_CFG_*` constants name the four `cfg_type` discriminants
(common `1`, notify `2`, ISR `3`, device `4`) the caller maps, and the
shared-memory one (`8`) `virtio_shared_memory` resolves: each region the
function declares, as its span or the reason it is no memory a driver may
map cacheable (see [Virtio transport](../drivers/virtio.md)), and
`VIRTIO_PCI_VENDOR_ID` (`0x1AF4`) identifies a virtio function. The
kernel's `provision_virtio_pci` walk (see
[Bus drivers](../drivers/bus.md#ring-0-virtio-pci-walk)) enumerates
through the `Bus` supertrait, picks the matching function, maps the
four windows through the `CAP_MMIO_MAP`-gated `MmioMapper`, and hands
the assembled `PciTransportWindows` (a `lib/virtio` type) to a
caller-supplied builder — so it names neither the concrete `Pci` type
nor the `PciTransport` it produces.

## Virtio-MMIO provisioning

`trait VirtioMmioBus: Bus`. The `virt`-platform counterpart of
`VirtioPciBus`. A virtio-MMIO device is presented as a single
memory-mapped register block discovered from the flat device tree;
the boot-time walk that maps it lives in ring 0, which may not name a
concrete `drivers/bus/*` type (`AGENTS.md` §8). This frozen seam lets
it call into the MMIO bus driver through `&dyn VirtioMmioBus`:

| Method                          | Capability gate                       |
|---------------------------------|---------------------------------------|
| `map_slot_window(base, mapper)` | `CAP_MMIO_MAP` (enforced by `mapper`). |

Unlike the PCI transport's four capability-selected windows, the MMIO
transport consumes exactly one window over the register block at the
slot's `BusDevice::address`. The kernel's `provision_virtio_mmio` walk
(see [Bus drivers](../drivers/bus.md#ring-0-virtio-mmio-walk))
enumerates through the `Bus` supertrait, takes the slot at the position it
is given, which must hold the `DeviceID` asked for (the bound node's own,
`hwdiscovery::virtio_mmio_block_slot`), maps its window through the `CAP_MMIO_MAP`-gated
`MmioMapper`, and hands the window to a caller-supplied builder — so it
names neither the concrete `Mmio` type nor the `MmioTransport` it
produces.

## Generic-PCI provisioning

`trait PciBus: Bus`. A non-virtio, DMA-driving PCI device — the
Raspberry Pi 4's VL805 `PCIe` xHCI USB host controller — exposes its
registers as a whole BAR and needs no MSI-X, so it consumes a smaller
seam than `VirtioPciBus`. A device-class driver (`drivers/bus/usb`)
reaches the PCI driver through `&dyn PciBus`, never naming the concrete
`Pci` type (`AGENTS.md` §8 / §17.4):

| Method                                | Capability gate                        |
|---------------------------------------|----------------------------------------|
| `map_bar_window(bdf, bar_index, mapper)` | `CAP_MMIO_MAP` (enforced by `mapper`). |
| `driver_window(bdf, bar_index)`       | Configuration-space owner.             |
| `enable_memory_space(bdf)`            | Configuration-space owner.             |
| `set_bus_master(bdf, master)`         | Configuration-space owner.             |

`map_bar_window` resolves the memory BAR's probed base/length and maps
it through the `CAP_MMIO_MAP`-gated `MmioMapper` (refusing I/O-port and
unused BARs). `driver_window` answers the part of a memory BAR a driver may
be granted: the BAR up to the first page holding the function's MSI-X table
or pending-bit array, which only the owner programs — a driver able to write
its own table could aim the function's messages anywhere. The kernel grants
a discovered xHCI controller exactly that window. `enable_memory_space` turns on decoding of the function's
BARs, and `set_bus_master` lets it issue upstream memory requests (its
DMA, and the writes that deliver its MSIs) or stops it. Only the owner of
the function's configuration space calls `set_bus_master`, as it hands
the function over or takes it back; nothing else makes a function a bus
master (`plans/IOMMU.md` IOM7). The BCM2711 bus driver
(`drivers/bus/pcie_brcm`) drives these for the VL805 (see
[Bus drivers](../drivers/bus.md#generic-pci-bar-hand-off-the-xhci--vl805-path)).

## Versioning

The driver trait surface is part of the frozen `abi-v1` contract.
Adding a method to any of the class traits, or adding a variant to
any of the `#[non_exhaustive]` enums above, is **not** an
in-place change — it requires a new versioned trait/enum under an
`abi-v2` module (`AGENTS.md` §2.4 / §9). `cargo xtask abi-check`
continues to be the cross-check authority for the syscall table; a
parallel guard for the driver surface lands with the userland
driver host change set.
