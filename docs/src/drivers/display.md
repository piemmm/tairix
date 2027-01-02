# Display drivers

Display drivers scan out what the compositor (`userland/gui/wm`) draws.
They implement
[`tairix_abi::driver::display::Display`](../abi/driver_traits.md) and are
loaded as user-space drivers; compositing policy and damage tracking live
above this trait, not inside it.

## Class trait

A display driver allocates every buffer its hardware reads, and a present
names one by id:

| Method            | Purpose |
|-------------------|---------|
| `output`          | the `DisplayMode { width_px, height_px, stride_bytes, format }` the output runs, or `None` with no sink |
| `frame_count`     | how many output frames a presenter rotates through: 1 where a present copies or transfers synchronously, 2 where the engine reads the frame while it shows |
| `alloc_buffer`    | a buffer of a size, in memory the device reaches: its `BufferId`, the shared region holding it and its stride |
| `free_buffer`     | give a buffer back; one the device may still read is kept until it no longer can |
| `present`         | show an output-sized buffer, of which only a list of `DamageRect`s changed, answering `Presented::Shown` or `Presented::Queued` |
| `service_events`  | collect what woke the display's event sources: the output moving, and a queued present latching (`Serviced { latched }`) |
| `memory`          | the device's own memory, for the monitor |
| `released`        | the seat moved on: show the text console, or black for a handover — and the text console after all, where it takes back a screen nobody came for |
| `set_power`       | switch the display `On` or `Off` (`DisplayPower`) |
| `as_accelerated`  | the hardware layer compositor, where the device has one |
| `hardware_cursor` | the cursor plane, where the device has one |

Pixel encodings are `DisplayFormat::Rgba8888` and `DisplayFormat::Bgra8888`
(4 bytes per pixel), premultiplied. The trait never panics: every refusal is
a typed `DriverError`.

### Buffers belong to the driver

The driver is the one component that knows its device's reach, contiguity,
coherence and translation domain, so it carves every buffer itself: a
DMA-capable engine with `shm_create_dma` under its own node's `Dma` grant (in
the device's IOMMU domain where it has one), a CPU-blit framebuffer with plain
shared memory. The display service grants each to the presenting client with
`shm_grant_peer`, and the client maps it. Whoever maps one caches it, and where the
engine snoops no cache what was drawn is settled to memory before a present names it
(`RtDeviceMemory`, `plans/GPU.md` GD12). A buffer belongs to the
configuration that allocated it and dies with it; a stale id is `NotFound`.
Each driver bounds what one configuration may hold by a budget derived from
the memory its device reaches, and a request past it fails closed (`NoSpace`).

A buffer is never given back while the device may still read it: unmapping a
DMA region tells the kernel the device has stopped mastering it, so a driver
whose device scans memory in place keeps a freed buffer until no list it
latched names it.

### One present in flight

`present` validates the whole damage list (`DamageRect::validate_list` —
non-empty, within `MAX_DAMAGE_RECTS`, each rectangle non-empty and on the
surface) before touching anything. A driver that copies or transfers the
frame answers `Shown`: every buffer it replaced is free on return. One whose
device reads the frame where it lies answers `Queued`: the buffer it replaces
is read until the device latches the new one at its next frame start, which
`service_events` reports. The display service posts the latch to the
configuration's event port as `DisplayEvent::Presented { seq, at_ns }`; a
present before it is refused `Busy`, by the client without a call and by the
service if one arrives. The service times what it shows on the monotonic
clock: a shown present when the driver's call returned (the reply's `at_ns`),
a queued one when its latch was taken from the driver's events or its deadline
abandoned it, and a latch posted late keeps the moment it happened.
`RemoteDisplay::on_screen` is the newest present known on screen, with that
moment. A latch the port refuses for room, or for the service's own
IPC budget, is owed and posted on the port's room wake, and one the kernel
had no memory for after `IPC_MEMORY_RETRY_NS`; only the latest is owed, since
a present latching answers for every one before it, and one refused for good
is given up and recorded by its running total. A driver whose pipe stops
completes a queued present at once, and one the hardware never latched
completes after a bounded deadline, recorded.

### The present right follows the live seat lease

Every request that acts for a seat is refused before any state is read
unless the caller holds that seat's live lease (`plans/DISPLAY.md` D4). The
framebuffer engine also captures its host's `DriverHost::seat_gate()` — a
`SeatGate` the kernel bound to the client's `SeatLease` — and consults it at
the top of `present`, so a client whose lease was revoked is refused with the
distinct `DriverError::SeatRevoked` before the surface is touched. A host
with no seat wired (headless, bring-up, unit seams) exposes no gate. See
[the seat model](../desktop/seat.md) for the ownership side.

### Switching the display off

`set_power` is how energy saving reaches the panel: the desktop's
screensaver display-off wait runs out, or the login screen sits untouched for
thirty minutes, and the presenter sends `SetPower` over `DISPLAY_ENDPOINT`; the
first input afterwards sends it back on. Both presenters sleep their display
through the one `tairix_display::DisplaySleep` state machine, so which
refusal means what and which display is switched back on have one
definition. The trait's default refuses `Unsupported`, which is the truth for
a surface with no power control of its own — a firmware linear framebuffer, a
VBE mode — and the presenter then keeps its screen black and still instead.
A driver that can reach the panel overrides it: the Pi 4's display engine
brings its outputs down, and virtio-gpu scans out nothing.

A power-down never outlives the configuration that asked for it.
`DisplayServer` switches a dark display back on when it releases a
configuration — the lease that made it ended, or a newer owner configured —
and a service that has just started knows nothing of the display's state, so
its first configuration switches it on too. The service learns that a lease
ended from the kernel's `DisplayLease` system notice
(`docs/src/abi/notice.md`), so a session that crashes behind a dark screen
leaves the machine lit for whoever comes next.

### Hardware layers

A driver whose hardware composites a stack of planes also implements
`AcceleratedDisplay`:

| Method           | Purpose |
|------------------|---------|
| `accel_caps`     | `AccelCaps { max_layers, max_width_px, max_height_px, per_layer_opacity, hw_scaling, band_free_blend }` |
| `present_layers` | show a bottom-first `AccelLayer` stack over opaque black, as `present` answers; no layer shows the black alone |
| `lends`          | whether it lends frames of its own; by default not |
| `lend_frames`    | a set of `LENT_FRAMES` (3) output-sized buffers for one window's client to draw in ([below](#frames-lent-to-a-window)) |

An `AccelLayer` names a buffer the driver allocated: the part of it shown
(`src`), where it lands (`dst_x`, `dst_y`, which may be negative) and at what
size (`src`'s unless `hw_scaling`), a constant `opacity` (`255` unless
`per_layer_opacity`), and whether it is `opaque`, every pixel shown so whatever
alpha it carries. `AccelLayer::validate` checks it against the caps and
its buffer's extent. A stack the engine cannot take is refused whole; the
compositor then presents the frame in software instead, never a partial
hardware frame.

`band_free_blend` states whether a translucent layer the engine blends
reaches the panel without banding — blended deeper than 8 bits a channel and
then dithered or carried that deep — as the desktop's own dithered blend
does. It is a fact shown to the user (the Switchboard, `sysinfo`), not a gate:
the compositor hands every engine a window's translucent content on a free
layer (`plans/GPU.md` decision 10). A driver states it only where `blendcheck`
(`userland/apps/blendcheck`) shows its blend matching the dithered one on the
real panel, as the HVS's does on a Pi 4 with its output dither on.

### Frames lent to a window

A window that covers the screen is one layer, and its client's GPU can draw what
that layer shows with no CPU between the two. A display engine with no
translation unit reads only what its driver allocated, so the client is lent the
driver's memory rather than the engine shown the client's (`plans/GPU.md`
GP9.18): `lend_frames` allocates a set, zeroed, which the presenter names in a
layer as it does any other buffer and has scanned for nothing else.

- **The client reaches them with a device and nothing else.** The desktop passes
  each region on `Lent` ([syscalls](../architecture/syscalls.md)): its client
  maps it nowhere and passes it to its GPU's driver, whose translated device
  maps it. So what a client writes there is its own picture, read by nobody
  else, and no program it hands the region to can keep it.
- **One set is out at a time, until its memory has returned from everyone.** What
  a client's device was mapped the driver cannot take back, and the kernel frees
  only once it is gone. The driver therefore refuses another set (`Busy`) while
  any region of the last is alive (`LendingMemory::lives`), whoever holds it and
  whichever presenter it was lent through, and budgets the set apart from the
  presenter's own buffers. The most a client gains by keeping one is that the
  next window is presented by copying.
- **A layer showing one is `opaque`.** No CPU has looked at what the client drew,
  so a translucent pixel in it shows as an opaque one, and nothing beneath is
  owed.

Of the shipped drivers `bcm2711_hvs` lends frames. How the desktop offers them to
a window and has them back is [the window manager's](../desktop/wm.md#frames-the-display-lends).

### The cursor plane

A driver whose hardware draws the pointer itself implements
`HardwareCursor`: `cursor_caps` bounds the image, `set_cursor` shows a buffer
as the pointer with its hot spot, `move_cursor` puts the hot spot somewhere,
and `hide_cursor` takes it off. The device has taken the image when
`set_cursor` returns, so the presenter may draw the next into the same
buffer at once. Moving a pointer on the plane presents no frame.

### The presenter side

A compositor names none of these traits. It presents through
`tairix_display::Presenter` — the mode, whether a present may go now
(`ready`), `present(frame, damage)`, `present_drawn(damage, draw)` for a
caller that draws the frame in place, `set_power` — and, where the device has
them, `LayerPresenter` (the caps, layer buffers it bakes into and settles, the
frames it is lent and whether the display reads one still, and
`present_layers` over the output frame as the bottom layer — a `Base` at an
opacity of its own, its frame copied in, `BaseFrame::Copied`, or drawn in
place, `BaseFrame::Drawn` — or over the engine's black where neither base nor
layer is given) and `CursorPlane`.
`RemoteDisplay` implements all three over `DISPLAY_ENDPOINT`:
it maps the frames the driver granted at `Configure`, copies each present's
damage into the frame the device does not read — or hands that frame to the
caller's draw, showing nothing should it refuse — together with whatever that
frame missed while others were shown, settles the rows drawn
(`MappedBuffer::settle`: `shm_sync`, which does nothing for a device that snoops),
and names it by id. What each frame
missed is `tairix_geometry::StaleFrames`, the one record a window's own two
frames are kept current by as well (`tairix_display::stale_frames`). How the
desktop uses the layers and the plane is [the window manager's](../desktop/wm.md).

## Shipped drivers

| Driver       | Crate                                | Surface source                            | Stage 4 status        |
|--------------|--------------------------------------|-------------------------------------------|------------------------|
| framebuffer  | `tairix-drv-display-framebuffer` (Run process over `tairix_display::Framebuffer`) | firmware linear framebuffer (GOP / Pi mailbox / `ramfb`) | host-side tests + riscv64 & aarch64 `ramfb` QEMU verticals + wasm32 browser-canvas vertical |
| vesa         | `tairix-drv-display-vesa`            | x86_64 VBE linear framebuffer (`ModeInfoBlock`) | host-side tests + x86_64 `ramfb` QEMU vertical |
| gpu_virtio   | `tairix-drv-display-gpu-virtio`      | a virtio GPU on virtio-mmio or virtio-PCI: frames are resource backings, the pointer its cursor, the console hosted on it; where the device offers Venus, its contexts, host blobs in the host-visible region and command streams, and the GPU served on its node's channel | host-side tests against a model device and a model renderer, fuzz harnesses over its reading of the device's answers and the renderer's Venus replies, aarch64, riscv64 and x86_64 QEMU verticals, and the x86_64 Venus verticals — with no unit, behind VT-d, and beside a unit its PCI host bypasses |
| bcm2711_hvs  | `tairix-drv-display-bcm2711-hvs`     | the Pi 4's HVS and HDMI pixel valves, driven natively, its encoders over `encoder-v1` | host-side tests against a register-level model |
| bcm2711_hdmi | `tairix-drv-display-bcm2711-hdmi`    | not a surface: each Pi 4 HDMI block, an `encoder-v1` encoder of the display engine and an `audiochan-v1` audio device | host-side tests against a register-level model |
| v3d          | `tairix-drv-display-v3d`             | not a surface: the Pi 4's V3D 4.2 GPU, served on its node's channel, its buffer transfers and render passes run through the tile buffer, its image copies and clears as texel moves and its dispatches on its compute dispatcher; its QPU compiler and admission | host-side tests against a model of the GPU and the kernel, and a QPU model; Mesa's disassembler and packet vectors |

The two linear-surface drivers are deliberate siblings, not duplicates:
`vesa` owns the VBE-specific decode, while the framebuffer path consumes an
already-parsed geometry record.

### `tairix-drv-display-framebuffer`

The framebuffer display service copies a presented frame into a
firmware-provided linear surface. Its crate is the `Run` entry point of
the `/System/Drivers/` bundle `devmgr` autoloads when a display node
carrying a `HwResourceKind::Framebuffer` resource is discovered, plus the
lib target holding its canonical bind table, and it holds no device logic
of its own: the linear-surface engine is `tairix_display::Framebuffer`,
the protocol engine is `tairix_display::DisplayServer`, and the loop that
hosts them is `tairix_display::service` (`lib/display`, one shared
definition, `plans/DISPLAY.md` D7b). None of them programs a display
controller; the service resolves its surface's `(phys_base, mode)`
fail-closed from its kernel-issued device-resource grants
(`sole_framebuffer`) and never scans out a guessed geometry.

`Framebuffer::open` validates the geometry and maps exactly
`stride_bytes * height_px` bytes through the host's `MmioMapper`,
which enforces `CAP_MMIO_MAP`. The framebuffer is therefore reached
only through a kernel-installed mapping, never through a pointer the
service synthesises. Its buffers are plain shared memory, none larger than
the surface, and one configuration's buffers hold no more than
`DISPLAY_MAX_FRAMES` surfaces together. A present copies only the validated
damage out of the buffer it names into the mapped window — one span per
rectangle row, or one span for whole rows of matching stride — bounds-checked
at every write, and answers `Shown`.

The hardware-tree framebuffer resource also carries its discovered CPU
memory policy. QEMU `ramfb` scans ordinary coherent guest RAM and therefore
stays write-back cacheable. A true CPU-written display aperture requests the
separate write-combining page attribute; a port that cannot encode WC refuses
that mapping rather than silently substituting Device or WB memory. On
aarch64, WC is Normal Non-Cacheable and remains distinct from bidirectional
coherent DMA in the software PTE metadata. Each span goes there in one
bounds-checked bulk transfer rather than a volatile store a word.

No current backend advertises y-wrap: a console may wrap its scan-out only
where the hardware reports wrapping and the visible and virtual heights align
to text rows. QEMU `ramfb` has no wrap primitive, and the Pi
firmware mailbox exposes virtual panning but does not prove wrap-at-end
semantics; treating either as wrap could scan beyond the allocation. The
retained console grid therefore keeps its correct coalesced damage repaint
until a discovered backend can guarantee bounded pan or true wrap.

The service binds the reserved `DISPLAY_ENDPOINT` (its manifest's
`CAP_IPC_BIND_PRIVILEGED` — a squatter cannot intercept presents) and
serves the `lib/display` protocol from a wait-set park that also holds the
kernel's display-lease notice: every request that acts *for a seat*
is gated on the in-flight caller's live seat lease
through `call_peer_seat`, but for `Query`, which a caller the seat is given to may
make before it takes the seat. `Configure` allocates the configuration's output
frames, `AllocBuffer` one more buffer and `LendFrames` a set to lend a window's
client, each granted to the calling process alone (`shm_grant_peer`) and the set
named by its regions too, which the caller passes on; a `Present` names a buffer
by id, so no frame byte ever crosses the IPC.

`QueryStats` is the one operation that acts for no seat: it describes the
*device* this service drives, for the monitor that draws graphics
utilisation (`DISPLAY_DEVICE_STATS`, served by `sysinfod` over this endpoint).
A lease is the wrong question about a device read — a monitor holds none
and never will — so it is gated instead on the caller's kernel-attested
`CAP_SYSINFO_HW` through `call_peer_origin`, the authority the hardware
inventory it details is already read under. It answers the cumulative
`busy_ns` / `idle_ns` — the device's own compositing load where its driver
accounts one (`Display::engine_busy_ns`, flagged `engine_load`), else what the
engine measured *around the driver's own present call* — the window they
partition opening at that present, so a refused present adds nothing and no
request an unauthorised caller can send moves the epoch;
what the device is (`DisplayDeviceReport`: its own memory, from
`Display::memory`, and the caps of its layer compositor and cursor plane),
the mode being scanned out, or none while there is no output, and the clock
that compositor runs at (`Display::engine_clock`), or none where the driver
knows none. A firmware framebuffer honestly reports no memory of its own, no
compositor, no plane and no clock.

#### The display follows its output

The output is the driver's: `Display::output` is the mode it runs for the
sink it has, or `None` with none (`plans/DISPLAY.md` D12). A driver whose
output can move hands `serve` its event sources (`DeviceWake`: an interrupt
line, a port, a posted call's reply); the loop parks on them beside the
endpoint, calls `Display::service_events` when one fires, and announces a
move on the counted `NoticeTopic::DisplayOutput` before it serves another
request — and once when it starts, so a client of an earlier instance
converges onto this one. `Query` answers the output: a mode and the rate it
scans at (`OutputMode`; `Display::refresh`, in millihertz, refused on the wire
outside `RefreshRate::MIN_MHZ..=MAX_MHZ`), or none. The rate is not part of
the mode — a mode is a frame layout, and a rate that changes alone rebuilds no
buffer — but a change of either is a move the notice announces. A driver whose
device states no timing, the framebuffers among them, answers no rate, and the
desktop paces it at `RefreshRate::ASSUMED`. A
`Configure` whose geometry is not the output's mode, and a `Present` of frames
shaped for another, are refused `Stale`; the configuration is not dropped, so
the frames serve again the moment the output runs their mode, and it still
ends only with its lease. A linear framebuffer's output never moves, so it
names no source.

Clients configure one way, `tairix_display::establish_display` (feature
`rt`): the event port bound and admitted to the endpoint, the configure, and
the `RtDisplay` that maps the granted frames and owns the port. What a
presenter tracks of it — the port, the present on screen and the one queued,
and the latches posted — is the `FrameRing` trait, which the desktop
session's frame bookkeeping is written over rather than over `RtDisplay`.

Lifecycle: the signed-bundle load gate clears `CAP_DRV_LOAD`;
`Framebuffer::open` maps the surface; dropping the `Framebuffer`
releases the window and its buffers (unload); calling `open` again reloads. The engine
and its unit tests live in `lib/display`
(`lib/display/tests/framebuffer.rs`); the QEMU verticals below drive
that same shared engine.

#### The client side of a present

`lib/display` also owns the three pixel-exact decisions every program
that presents has to get right, in `tairix_display::scanout`: how many
bytes a frame is for a given mode (`scanout_len`, refusing a zero
extent, a stride too short for one scanline, or a size that overflows),
which byte order the mode's format wants (`ChannelOrder::for_format`,
refusing a format it has no software encoding for rather than guessing
and rendering the screen in false colour), and whether a damage
rectangle is a sub-region or the whole frame (`sub_screen_damage`,
falling back to a full present rather than presenting a wrong region), and a
region of changes as a present's damage list of a given length, merged by
the least growth past it (`fitted_damage`).

They live here because getting any of them wrong is visible on the
whole screen, and two programs need them: the compositing window
manager, and the graphical login screen — which may not depend on the
window manager. What is deliberately *not* shared is the composition
itself: a compositor blending many windows through a back buffer and a
login screen blitting one surface are different loops, and both encode
their result through the one `ChannelOrder::encode`.

A composite loop encodes a whole row span at once through
`ChannelOrder::encode_run` — that same per-pixel encoder walked four
output bytes at a time, not a second spelling of the channel order. It
writes `min(pixels.len(), out.len() / 4)` pixels and returns that count,
so a short frame slice truncates rather than panicking or overrunning, a
longer one keeps its tail, and a trailing group of fewer than four bytes
is never half-written; the window manager passes one row span of its
back buffer with the frame bytes for that same span and checks the count
against the pixels it offered. There is no bulk-copy shortcut for the
order that already matches the pixel in memory: `tairix_raster::Pixel`
carries no layout guarantee to copy through, and a matching order is
already a four-byte move per pixel with no shuffle left to remove.

#### QEMU integration vertical

The framebuffer-display vertical (`tests/integration/framebuffer_display_vertical`)
drives the driver against a **real** emulated framebuffer over the
production boot, on every port with a `ramfb`: its shells are
`framebuffer_display_qemu_riscv64`, `framebuffer_display_qemu_aarch64`
and, for the VESA driver below, `vesa_display_qemu_x86_64`, each enrolled
in `cargo xtask test --qemu`.

Once the boot completes, the vertical programs QEMU's `ramfb`
(`-device ramfb`) over `fw_cfg` DMA so a static, page-aligned surface in
the kernel image becomes the board's scan-out, finding `fw_cfg` through
the tree the boot read on a device-tree board. It loads the signed `.rxe`
through the production load gate (`tests/integration/driver_gate`) and
drives `load → use → reload → use → unload`, mapping the surface through
the capability-gated `tairix_kernel_virtio::KernelMmioMapper` and reading
every presented frame back through a second window over the same physical
range. Then the present right follows the live seat lease (an
administrative revoke has the next present refused before the surface is
touched, and the new foreground's fresh lease presents), and a
hot-attached display mints a seat of its own that its detach destroys
(`plans/DISPLAY.md` D4, D6). The `fw_cfg` DMA protocol lives once in
`lib/fwcfg` (`tairix-fwcfg`); each port supplies only its transport, the
MMIO one on both `virt` boards and the IOport one on x86_64.

`tests/integration/framebuffer_display_wasm32`
(`tairix-test-framebuffer-display-wasm32`, enrolled in `cargo xtask test
--wasm`) is the wasm32 sibling: it drives the **same** framebuffer driver
in a real headless browser, against a static RGBA8888 surface in WASM
linear memory. Because wasm32 has no MMU, the surface is mapped through a
capability-checked `WasmMmioMapper` — a bounds- and `CAP_MMIO_MAP`-gated
view of the one in-memory surface, the MMU-less analogue of
`KernelMmioMapper`. Each presented frame is read back two ways: through a
second independently-mapped window (the bytes reached linear memory) and
through the new `tairix_host_present_framebuffer` host import, which
paints the surface onto an HTML `<canvas>` and returns the count of
pixels that survived the canvas round-trip — so the vertical proves the
pixels reach a genuine display surface, not just memory. The signed
`.rxe` goes through the same production load gate
(`tests/integration/driver_gate`) and `load → use → reload → use → unload`
lifecycle as the bare-metal verticals, over the shared surface geometry;
the driver itself is byte-for-byte the same. See `docs/src/platform/wasm32.md` for the host
loader and harness.

### `tairix-drv-display-vesa`

The VESA driver presents the linear framebuffer a VESA BIOS Extensions
(VBE) mode exposes on a legacy x86_64 PC. Because the kernel cannot
re-enter real mode to issue VBE BIOS calls, mode selection happens in
the bootloader; the boot stub captures the 256-byte VBE `ModeInfoBlock`
(VBE function `0x4F01`) for a 32-bpp direct-colour linear-framebuffer
mode and hands it to the driver host as a boot capability.

`parse_mode_info` decodes and validates that block, accepting only a
supported mode whose linear-framebuffer attribute is set
(`ModeAttributes` bits 0 and 7), the direct-colour memory model
(`MemoryModel == 6`), 32 bits per pixel with 8-bit channel masks, and a
channel layout that is either `Bgra8888` (red at bit 16) or `Rgba8888`
(red at bit 0). A zero `PhysBasePtr`, a stride too small for one
scanline, or any other layout fails closed (`DeviceFault` /
`LengthOutOfRange` / `Unsupported`), so the byte-preserving `present`
copy never mis-renders.

`open` then hands the decoded geometry to the shared linear-framebuffer
engine, `tairix_display::Framebuffer`, which maps exactly
`stride_bytes * height_px` bytes at the reported `PhysBasePtr` through the
host's `MmioMapper` (which enforces `CAP_MMIO_MAP`); the framebuffer is
reached only through a kernel-installed mapping, never through a pointer the
driver synthesises from the block. Buffers, presents and lifecycle are the
framebuffer driver's: `register` clears `CAP_DRV_LOAD`, dropping the engine
releases the window (unload), and calling `open` again reloads.

#### QEMU integration vertical

`tests/integration/vesa_display_qemu_x86_64` (`tairix-test-vesa-qemu-x86-64`)
is the x86_64 shell of the framebuffer-display vertical above, through the
VESA driver: the surface reaches the driver as the VBE `ModeInfoBlock` a
bootloader's mode query (`0x4F01`) would report, which the vertical
synthesises from the surface's geometry and the driver decodes with
`open`. The block's encoder is host-tested by decoding it back through
this driver's `parse_mode_info`.

### `tairix-drv-display-gpu-virtio`

A virtio GPU (virtio 1.2 §5.7) as the seat's display, on either transport,
and its 3D device served as a GPU where it offers Venus; one signed bundle
binds both transports. Kernel discovery publishes device type 16 as a `Display` node,
the first marked `ConsoleHost`.

- **The output** is the first scanout the device reports enabled, at the size
  its display information states, else the preferred timing of the EDID it
  offers; its rate is the EDID's for a timing of the size it shows, the
  preferred timing first, and none where the EDID has no such timing or the
  device offers no EDID. A `VIRTIO_GPU_EVENT_DISPLAY` configuration change
  re-reads both.
- **Presents.** Each frame is the backing of a 2D resource made at its first
  present, which transfers it whole. The device may run its control queue's
  commands in any order and answer one before it has run it (virtio 1.2
  §2.6, §5.7.6), so every display command carries `VIRTIO_GPU_FLAG_FENCE` —
  an answer without its fence is a device fault — and a present goes in stages,
  each published with one notify once every command before it has been
  answered: a new frame's creation, its backing, a transfer per damage
  rectangle, the scan-out switch, then a flush per rectangle beside the
  unreference of the frame it replaced. A present that switches frames is
  three stages, one that does not is two, and it answers `Shown` once the
  last has run.
- **Many requests at once.** The control queue is a `TicketQueue` as deep as
  the device lets it be (256 descriptors on QEMU's 3D device), each request
  written in a command slot of its own, so the device answers each in its own
  time and a stage waits for its own answers alone. The display path keeps
  a batch's descriptors and slots, which no 3D work can take, so no fence,
  however long, holds a display request back. A display request the device
  leaves unanswered keeps its slot, and no display request is sent until the
  device answers it — reminded meanwhile at most once a command's budget —
  while 3D work goes on. A frame presented meanwhile is refused
  `DeviceOffline`. Once the device has answered what it was late with, the next
  frame it is late with is refused `Busy`: it is behind, not gone.
- **3D work: Venus.** At bring-up the driver negotiates 3D commands, blob
  resources and contexts initialised for a capset where offered, and reads
  the device's capsets, at most sixteen; it takes Venus work where the device
  lists the Venus capset (at most 1 KiB, read whole) and its node holds the
  host-visible region, and records either way (events `24925`, `24926`).
  `create_context`, `destroy_context`, `create_blob`, `destroy_blob`,
  `map_blob`, `unmap_blob` and `submit_3d` each publish one command and
  return; its answer comes back as a `Completion` carrying the tag its sender
  gave it (`poll`, `completion`, `wait_for`), in the order sent among those
  answered together. A context or blob is named only once the device answered
  its making; a refusal leaves nothing behind, and an answer saying neither
  leaves what it named unusable and its id never given again. Only a
  submission is fenced, on its context's ring (`0`–`63`, ring `0` the
  context's CPU timeline), since its work outlasts the device's taking it. A
  command making, mapping or ending an object is answered as the device has
  carried it out. Fenced, an unmap would not be: QEMU puts one off until no
  processor can reach the memory, and answers a fenced one only as a later
  command's fence is reached, which unmaps filling the queue leave no room to
  send. The host never answers a ring fence on a context that is gone, so
  `destroy_context` is refused while a submission to the context is out. A blob is host memory (`BLOB_MEM_HOST3D`), mapped at a
  page offset of the host-visible region that holds it whole, and the map's
  answer states the caching the driver maps its part with. A submission's
  stream is a whole number of words, at most 1 MiB, in the sender's DMA
  memory until its answer. 3D work may hold the slots and descriptors the
  display path leaves it, answers unread included; past that it is refused
  `Busy`.
- **The GPU it serves.** Where the device takes Venus work the driver serves
  it on its node's channel ([`gpu-v1`](../abi/gpu.md)), binding the node's
  channel block restricted to `CAP_GPU` and publishing a `tairix,gpu` child
  once the GPU is made (events `24927`–`24929`). The kernel binds that
  channel only for a node a DMA translation unit translates, or on a
  platform with none; refused, the driver records why (`24928`) and goes on
  driving the display. A thread of its own probes
  the host — an instance, its first physical device, its extensions, its
  properties and the granularity it bounds robust accesses at, a queue
  family taking dispatches, drawing too where one does — its transfers
  reaching depth and stencil wherever it runs graphics work, whether or not
  the seam draws there — and beside it the host's first copy engine where it
  has one, a family running transfers and nothing else, its queues within the
  rings the first leaves and its image copies at the host's granularity — its
  memory types and its features — and states it through
  `tairix_gpu::Device::hardware`:
  transfers, compute and, on a host drawing with the software device's
  meaning, rendering over buffers and images; of each format the uses an
  image, a texel buffer, a sampler, a vertex buffer, an attachment or a
  resolve makes that the host serves; anisotropic filtering,
  mirror-clamp-to-edge and, on a host drawing, dual-source blending, logic
  operations, depth clamping, wide lines, large points, stores from the
  vertex and fragment stages and a record's first instance, each where
  offered; each shader capability the host runs but the subgroup ones — a
  Vulkan host forms a module's subgroups as it chooses, so the seam's cannot
  be had on it — the SPIR-V its Vulkan takes, and a host-visible memory type
  only where it is coherent, since the renderer flushes nothing. A host whose
  every device-local type is host-visible has the first of them stated ahead of
  the rest as one that is not, so what the CPU never reads takes no room of the
  region; `tairix_gpu::serve` hosts the device for every client. A
  host without `robustBufferAccess2` or zero-initialized workgroup memory
  serves no GPU: the seam's one meaning for what a program reads past its
  bindings or before it wrote it needs both, and the device is made with
  them enabled with the features its capabilities need. Each
  context is a virtio-gpu context of its own holding a Vulkan instance, a
  device and a queue for each the device states, each on a ring of its own,
  and a command pool for each family, a job's command buffer from its queue's;
  a 256 KiB shared blob holding its reply stream, an exchange area, a
  release area, an area for a zero-fill and its job stream; and a feedback page.
  No context reaches another's memory, so
  the device states no `Features::SHARED_MEMORY` and refuses every export.
  Every object is made in an exchange of
  its own, answered before anything names it, because a failed creation
  followed by a command naming its object is fatal to the context on the
  host. Memory is one allocation with one buffer over it, zeroed before it
  is answered — host-visible memory, a blob mapped into the region, through
  the driver's mapping, device-local memory by a fill. Where the device states
  two families every buffer, and every image made for copies, is made for
  both at once (Vulkan's concurrent sharing), so what one family writes the
  other reads with no ownership transfer; an image no copy reaches stays the
  first family's. A job is one command
  buffer, a barrier before each command, its last command writing the job's
  number into a slot of the feedback page; it crosses in parts of at most
  96 KiB, the last on its queue's ring and the rest on ring `0`, and is done
  only once its number reads back, since the render server retires a dead
  worker's fences as if they had landed. A job holds its slot until its
  number is read, since jobs on different queues end in any order, and a
  device-local zero-fill writes into a slot of its own, one fill at a time. That
  fill waits behind what its client has the queue do, so it travels through an
  area of its own, and nothing else the context asks waits with it.
  A context lost — a part refused, a number that never landed, its watchdog
  — sends nothing more, answers the work and the exchange it still holds at
  once, refused, and ends once nothing of it is with the device, what it was
  waited on for included: a device need never answer a fence on a context it
  ended, so the driver ends none it has work of. Commands
  letting objects go cross the release area on ring `0`, never behind the
  context's jobs, since whatever used those objects has finished; a memory's
  charge is given back once the device has carried out its free, and memory
  a lost context lets go stays charged until the context goes, its end being
  what frees it on the host. A part of the region is handed out
  again only once the device is known to map nothing into it, and memory a
  blob may still name is never freed: a map or unmap refused or answered
  unreadably leaves both kept. An allocation the region has no room for waits
  for every part on its way back when it asked, and no other, before it is
  refused, so memory let go is there to be had again. Control orders and waited exchanges wait for
  the device's answer untimed; only jobs, whose length a client chooses,
  carry the watchdog. An exchange whose commands or replies outrun the shared blob's
  16 KiB areas crosses a blob made for it, its stream ending by pointing the
  renderer back at the context's reply area. Every refusal of an exchange
  but the device's, or for its context's loss, comes before anything is sent, so
  what was made before it is let go; a release that cannot be queued loses its
  context, whose end
  frees everything on the host. That end, and a blob's, want no memory: an
  order keeps one place with the display loop until its answer is acted on, and
  what makes a context or a blob leaves its place to what lets it go, its
  context's limit paying for it. A refusal reaches the seam as what it means
  there: one the host does not do as `Error::Unsupported`, a value past what
  the protocol carries as `Error::TooLarge`, and a device that faulted, is gone
  or no longer knows what it is asked of as the context's loss, which is then
  lost; any other is `Error::OutOfMemory`, a blob or a mapping the host would not
  make among them, and a memory or a sampler past what a device of the host's
  holds at a time. Neither that count nor a full region refuses anything while
  what was on its way out when it was asked for may yet make room.
- **Compute.** A bind set is a descriptor set layout and a pool holding the
  one set, the layout let go once the set is written; a compute pipeline is
  its module, its sets' layouts and its pipeline layout, the module and the
  sets' layouts let go once it is made. Each module is folded before it is
  sent (`Admitted::fold`): specialized as the seam specialized it, and every
  value it could read unwritten defined. It is then
  [guarded](../lib/spirv.md#the-guard-pass) (`Admitted::guarded`): every dynamic
  index is held within the level it steps into, which Vulkan's robustness does
  not do even of a buffer, a read past it zero and a write past it nothing;
  every integer is given one answer, every promise the module makes of itself
  withdrawn and every output started; so the host compiles the one meaning the
  seam admitted. The pinned modules are guarded alike. The guarded module, not its
  source, is held to what the host states (`runs_module`): one whose guard
  needed a capability the host lacks is refused as `Error::Unsupported`. A dispatch binds its pipeline, sets and push
  constants after the barrier before it. An indirect dispatch's three counts
  are copied into the job's slot of the feedback buffer and held to the
  device's by the pinned `indirect_counts` pass, then dispatched from there:
  counts past the device's are zeroed and the slot's fault word set, so the
  dispatch runs nothing and the job is answered `Loss::Fault`, losing the
  context, as the software device judges it.
  The display loop alone publishes to the
  control queue: the GPU side's orders reach it through a desk it serves last
  in each service of the device, after every display command it waited for,
  since such a wait takes the interrupt a 3D answer raised. A message on a
  port (`desk_endpoint_for`) only this process may send to rouses it for the
  desk, and an answer thread hands each answer to the work waiting on it.
  Orders are carried out as they came, but that one unmap alone is with the
  device at a time and what comes behind it passes those waiting: QEMU takes
  up nothing it is asked after an unmap until the memory is out of every
  processor's reach, so a program letting a hundred memories go would hold the
  display's commands up behind them all. The contexts with unmaps waiting take
  turns, so none waits behind all that another lets go. That thread also sends a
  context's waiting work through its shared memory, so nothing that waits on
  the desk holds a lock the answer thread takes: an exchange holds the shared
  memory only while copying into or out of it.
- **Images.** A format's use by a shader through an image is stated only
  where the host's robust image access reads past an image's edges as zeros,
  any image use only where the host copies the format both ways, and a float
  depth format only where the host's unrestricted depth range keeps a depth
  copied in as the software device does, and a depth or stencil format only
  where the queue family runs graphics work too — the only family Vulkan
  copies and clears them on, chosen where the host has one;
  `Depth24PlusStencil8` is the host's
  24-bit depth, or where it renders none its float depth and stencil, whose
  depth the seam never copies. From Vulkan 1.3, or with its extension, the
  host states its format features in full: a depth is stated sampled only
  where it is also compared, and storage reached through a binding naming no
  format only where the format says it is, a module then reaching it so
  whatever the device features; an older host compares every depth it
  samples, and its device features grant every format the seam stores that
  reach. An image is asked of the host's image format properties before it is
  made, as it is to be made: cube-compatible where a square of one sample with
  six layers or more — and where the host makes no such image of its format,
  made without, any view but a cube's made of it — and of a mutable format
  where it has an sRGB twin, listing the two from Vulkan 1.2. From Vulkan 1.3
  the memory it needs is asked of its description in the exchange that makes
  it; before, once it is made. That memory is whole runs of the host's
  buffer-image granularity, so no buffer beside the image shares a run with
  it. Once bound it is taken from the undefined layout to the general one it
  is kept in and cleared, in the context's utility turn, so it reads zero
  whatever its memory held; but one no pass keeps is not cleared, since nothing
  reads it before a pass does. A view is made for the uses of its image its
  format offers; a sampler clamping to its border is made twice in one
  exchange, its border read as floats and as integers, and a binding names
  the one its texels read as; a texel buffer is a view of its memory's one
  buffer, made for both texel uses, so a format offering only one is stated
  for neither. Copies name the host's regions in texels, and a clear its
  colour as the floats, signed or unsigned words its format reads. A
  filter's weights are stated at the host's sub-texel and mipmap precision,
  a host stating fewer bits than Vulkan's floor of four refused.
- **Drawing.** A host draws with the software device's meaning or the device
  states none: Vulkan 1.3, where rendering without render pass objects (with
  its feature) and binding vertex buffers at their sizes are core, so an older
  host, whose extensions for both bring dependencies of their own, draws
  nothing; `maintenance5`, whose point a pixel wide where no stage sizes it and
  index buffer bound at its size the seam's meaning needs; full 32-bit indices, independent blending and a clamped depth bias;
  and strict lines, or rectangular ones asked of every pipeline through the
  line rasterization extension. A render pipeline is its folded modules, its
  layouts and one graphics pipeline naming its targets' and depth-stencil
  formats, its viewport, scissor, blend constant and stencil reference set by
  each draw, each target's write mask the channels the seam narrowed it to. A
  pass is one rendering instance in the general layout every image is kept
  in, storing each attachment a pass keeps and resolving by the average of its
  samples,
  which no sRGB format is stated as, since a host may average its samples
  encoded. A draw binds its vertex buffers and indices at their sizes, its
  indices in whole ones and an empty range at its buffer's start, so a robust
  read past one reads nought; and its scissor held to the pixels its viewport
  covers, so the host holds a point or line to its viewport as clipping holds
  a triangle there. A format is stated with four samples only where the
  host places them at the standard positions and makes an image of four
  samples of it, at the widest side stated, for every use the seam's image of
  it may have; the widest side is held to the host's framebuffer, and the
  viewport bounds rounded inward to whole pixels. Without
  `multiDrawIndirect` an indirect draw reads one record. Where the host draws
  no first instance from a record, at most 256 records a draw are copied into
  the job's slot of the feedback buffer and held there by the pinned
  `indirect_records` pass before the draw reads them, each check after a
  barrier, as each reads and writes the slot's fault word: a record naming a
  first instance is zeroed and the fault word set, so the job is answered
  `Loss::Fault`, losing the context, as the software device judges it. A
  pass whose checked records outrun the slot renders as several rendering
  instances in turn, each copying its records over the slot only after a
  barrier past the draws before, loading what the one before stored, and the
  last alone resolving.
- **Ordering across the queues.** The pointer image's transfer is fenced and
  answered before the cursor queue names it, as the specification requires
  of `UPDATE_CURSOR`.
- **The cursor plane.** A pointer image is copied into the driver's own
  64 × 64 image, transferred, and shown on the cursor queue at its hot spot.
- **The console.** It is hosted at the output's mode under the node's DMA
  grant, shown as a resource of its own while the seat shows text, its rows
  transferred on its damage wake, and re-hosted when the output moves —
  after a refusal too, its memory having gone back to the kernel.
- **Power.** `SET_SCANOUT` naming resource 0 switches the output off.
- **Memory.** A buffer the device may still read is never unmapped: a shown
  frame given back keeps its resource until replaced, a backing whose detach
  the device never answered is held, and a resource an unanswered batch may
  have made — a frame's, the console's, the pointer's — is unreferenced
  before its memory is used again or given back.

### `tairix-drv-display-bcm2711-hvs`

The Raspberry Pi 4's display engine, driven natively rather than through the
firmware: the fifth-generation HVS composites the seat's surface into
the pixel valves feeding HDMI0 and HDMI1, and each HDMI block is an encoder
driven over [`encoder-v1`](../lib/encoder.md) by its own driver.

- **Its node.** The aarch64 port states the engine's fixed wiring on the HVS
  node, which the image's display overlay enables: the HVS window `hvs`, the
  pixel valves' windows `valve2` and `valve4` with `Encoder` links `hdmi0`
  and `hdmi1` to the blocks they feed and the valves' interrupts after its own
  (`tairix_vcmailbox::ENGINE_OUTPUTS`),
  the core clock's link, its bus's DMA windows, and the discovery-only
  `ConsoleHost` fact in place of a boot display node, so no generic
  framebuffer service binds the firmware's surface ([aarch64
  platform](../platform/aarch64.md)).
- **Takeover.** The engine first asks the firmware the size of the screen it
  lit (`GET_PHYSICAL_WH`, tag `0x0004_0003`, which the mailbox service admits
  only for the HVS node's driver) and has the kernel host the console on a
  block it owns below the HVS's DMA window from the bottom of memory, at that
  size (`console_adopt`), so nothing writes or scans out memory the firmware
  may take back; a console that cannot be hosted ends the driver with the
  firmware told nothing. The call waits until the boot has handed the console
  to `login`, so the takeover's mode set, which blanks a sink while it
  re-locks, never lands under the Supervisor window or a passphrase prompt.
  The engine then tells the firmware the display is the ARM's
  (`NOTIFY_DISPLAY_DONE`, tag `0x0003_0066`, which the mailbox service admits
  only for the HVS node's driver) and records the answer: the message header
  is all the firmware answers for a tag with no values, so a refused message
  is logged with the firmware's codes, and the display is taken over
  regardless, since a refusal would otherwise leave it with no driver. It
  brings down whatever pipe
  the firmware left running — the valve's video stopped and its pixels
  drained, the encoder disabled, the valve reset, the HVS channel the
  output's mux names stopped, the encoder powered down — before it sets the
  HVS up and every mode itself.
- **The mode set.** Up: the channel's lists written and the output muxed to
  it, the channel started, the encoder configured, the valve configured and
  enabled, the encoder prepared, the valve's video started, the encoder
  enabled. Down is the reverse. The encoder server holds the engine to that
  order, and the engine's tests run against it. An output whose sink lost
  what its link set it up with — the encoder's connector counting a lost
  link — is brought down and up again, the surface and its frames kept.
- **The surface.** The display takes the mode of the first output, in valve
  order, with a sink it can drive, and reports that output's timing as the
  rate the desktop paces at. Another connected output shows the same
  surface scaled to its mode with its aspect kept — the polyphase filter
  enlarging or shrinking by up to a third, the trapezoidal one shrinking
  further, through the Mitchell–Netravali kernel in display-list memory.
- **Its busy time is its compositing load** (`Display::engine_busy_ns`): every
  layer's pixels at each output's refresh, as the core clock composites them,
  against the clock's ceiling, held for as long as the stack is shown — the
  same model that floors the core clock. The display service reports it in
  place of the time its present calls took, which for a scan-out compositor
  is next to nothing whatever it composites. The core clock is told beside it
  (`Display::engine_clock`), as its clock link answers when asked: the CPUs
  and the GPU hold it up too, so what the engine last asked for says nothing
  of the rate it runs at.
- **Its blend is band-free.** The HVS blends wider than 8 bits a channel, and
  each channel is dithered to the outputs' 24 bits — the rounding error
  carried along the line, with a ±½ LSB noise restarted every frame — set
  while the channel is stopped, so its caps state `band_free_blend`.
- **Presents write no pixel.** The engine carves every buffer its presenter
  fills in memory the HVS reaches, under the node's DMA window, and the
  display service grants it. The HVS reads past every cache, so whoever draws in
  one does it through its caches and settles it before a present names it, as the
  engine does the pointer's images. A present writes each running channel a list
  naming the buffers — the output frame or one plane per layer, bottom first,
  cut where a layer runs off the surface and scaled by the HVS's filters, and
  the pointer on a plane of its own above, over the channel's background
  filled black, which is all a stack of no layer shows — into the stack slot the channel
  neither composites nor latches next, and is `Busy` while no slot is free.
  Every running output's list is built before any is written: a stack one
  output cannot composite, its scaled layers outrunning that output's share of
  the line buffer, is refused `OutOfRange` with nothing moved. It answers
  `Queued` until every running channel has latched the list between two frames, so
  a present never tears and the
  presenter draws its next frame into the buffer no list names. An output
  brought down or switched off latches what it waited for at once, and a
  present the display service abandons at its deadline is withdrawn, leaving
  the stack the outputs latched before it. An output coming up is given the
  stack standing, and one that cannot show it shows black until the
  presenter's next one.
- **A present is answered as its frame begins.** A channel takes its next list up
  about as its pixel valve has sent the last line of the frame before, and has by
  the next one's first: the valve raises an interrupt at each, and the engine
  looks at the list the channel composites on both. The HVS's own end-of-frame
  interrupt comes too early to tell, while the old list is still composited.
- **The cursor plane.** A pointer image is copied into one of the engine's
  own, and the pointer's position, size and image words are rewritten in the
  lists the channels read, so moving the pointer presents nothing; a changed
  size is narrowed first, so no state between the writes reads past an image.
  While a present waits to be latched the pointer is rewritten in the list it
  latches alone, so it reaches the screen with that frame rather than ahead of
  it, and a present withdrawn instead leaves it moved in the list still shown.
  An image a list stopped naming is drawn into again only once two frames
  have ended on every running channel.
- **Memory a list names is never given back.** A buffer freed while a list a
  channel composites or latches next names it is kept until none does:
  unmapping it tells the kernel the HVS has stopped reading it. The valves
  raise their interrupts only while something waits on them.
- **It lends frames.** The HVS has no translation unit and reads nothing above
  1 GiB, so a full-screen window's client is lent three frames carved as the
  presenter's buffers are, within a budget of their own as large as the
  presenter's. A layer naming one marked opaque takes its alpha as full
  (`Alpha::Opaque`), so the GPU's copy is the last anyone makes of a frame. No
  other set is lent until every region of the last has returned to the kernel.
- **Where the screen goes.** While the seat shows text the outputs show the
  boot console's surface scaled to fit; while another presenter takes over
  they show black, and a departed presenter's buffers are never shown
  again.
- **The core clock.** Each encoder is told what its pipe carries at the core
  clock's ceiling (`clock-v1`'s highest rate): a deep-FIFO valve composites a
  line's active pixels with an 8 MHz margin and no less than nine tenths of
  the pixel clock, a shallow one keeps pace with the clock. The core clock is
  raised to at least 500 MHz for a mode set and settles at what the running
  outputs need: raised before a channel can latch a larger stack, and lowered
  only once none still composites one. A rate the clock refused is not asked
  again until another is needed.

QEMU models no HVS; the register-level model carries the host tests and the
metal run is `plans/SOUND.md` SND19q.

### `tairix-drv-display-bcm2711-hdmi`

Each of the Pi 4's HDMI blocks as an [`encoder-v1`](../lib/encoder.md)
encoder and an [`audiochan-v1`](../lib/audiochan.md) audio device, its sink
found and its mode chosen by the driver
while the display engine takes it through the mode set and the mixer plays
through it. One thread serves both (`tairix_encoder::serve_with_audio`).

- **The connector.** Each hotplug line wakes it to read the connector and the
  sink's EDID over E-DDC on its DDC bus, a block at a time, retrying a sink
  still powering up. A sink whose EDID cannot be read is given 1024x768 at
  60 Hz as DVI.
- **The mode.** The sink's preferred timing when the transmitter, the link
  and the engine's pipe all carry it, else the largest they do. A DVI sink is
  held to a single link's 165 MHz, an HDMI sink to the rate its EDID states,
  and rates past 340 MHz need SCDC. A timing with an odd part of a line is
  passed over: the pixel valve clocks two pixels at a time. Where the board
  shares the 2.4 GHz band (the node's `wifi-2.4ghz-coexistence`), a link
  inside its first channel is pulled down to 238.56 MHz.
- **The mode set.** Configure floors the state machine clock at one percent
  over the pixel clock and the pixel path's clock for the rate, brings the
  PHY's PLL up and sets the timing; prepare sets the colour conversion —
  limited range for a consumer timing to an HDMI sink — and the FIFO; enable
  starts the video, switches the scheduler to HDMI, sends the AVI `InfoFrame`
  (the vendor frame too for one of the four 4K timings named by its HDMI
  code), and recentres the FIFO. A configure or an enable the hardware
  refuses is undone.
- **Scrambling.** Above 340 MHz the sink is told over SCDC to expect a
  quarter-rate clock and a scrambled link, then asked on a one-shot deadline,
  a second later, whether it sees it, and told again until it does. A sink
  replugged under a scrambled link has forgotten it, so the connector counts
  a lost link and the engine sets the output up again.
- **The state machine clock.** A register reached without it stalls the bus,
  so it is held while an output is up, while a stream is configured, and for
  each read of the connector, and let go otherwise; an output the firmware
  left running keeps the rate the firmware gave it until it is brought down.
- **Audio.** The jack is present while a connected HDMI sink declares audio.
  The endpoint offers the widest layout the sink's speakers place without a
  gap — stereo, 5.1 or 7.1 — at the rates its descriptors name for that many
  channels, a descriptor covering every count up to its own as CTA-861 has
  it, and refuses a layout whose
  speakers the sink lacks, and states the widest sample the sink takes as its
  resolution, which the mixer dithers to. A stream is fed to the MAI by a
  DMA4 channel as IEC 60958 subframes carrying the rate and the sink's word
  length, the bits below it sent as zero, and the MAI is clocked from the
  DVP's audio clock, so a stream outlives an output brought down. While the link sends, N is the HDMI specification's
  recommended value and CTS the nearest whole count of the TMDS clock, and the
  audio `InfoFrame` names the channels' speaker allocation. A sink leaving
  keeps what the endpoint offers; a new sink's offer is a jack change, which
  the mixer re-reads.
- **Sound is the video's companion, never its precondition.** A node that
  links no audio clock or audio DMA line, or whose audio line opens no channel,
  is stated (`hdmi: the transmitter carries no sound`, with its cause) and its
  encoder served alone: the display comes up, and only HDMI audio is absent.

QEMU models no HDMI block; the register-level model carries the host tests
and the metal run is `plans/SOUND.md` SND19q.
