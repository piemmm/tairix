# Hardware detection and driver autoload (`tairix-devmgr`)

TAIRiX detects the hardware actually present at boot and autoloads the
matching drivers; it never ships a hand-maintained, per-image static
device list (`AGENTS.md` §18). Three pieces compose:

1. **The hardware tree** (`lib/abi/src/hwtree.rs`): the single,
   architecture-neutral inventory of detected buses and devices. Each
   node carries a stable id, its parent, a device class, its **match
   keys** (device-tree `compatible` strings, PCI `vendor:device:class`,
   USB `vid:pid:class`, virtio device ids), and its resource needs
   expressed as capability-grant requests — never ambient handles
   (`AGENTS.md` §18.1).
2. **Per-architecture discovery** (`AGENTS.md` §18.2): each
   `kernel/arch/<target>/` port normalises its platform's native source
   (FDT, ACPI, host query) into the tree. Architecture-specific parsing
   never leaks past the port.
3. **The device manager** (`userland/system/devmgr`): the user-space
   matching policy this page documents. Matching is not kernel code
   (`AGENTS.md` §4 — microkernel-leaning).

## Matching model

A driver declares the nodes it can drive in the **bind table** of its
signed manifest: up to `DRIVER_MANIFEST_MAX_BIND_KEYS` entries, each a
`DriverBindKey` pairing one `HwMatchKey` with a bind `priority`
(see [driver lifecycle](./lifecycle.md) for the `.rxe` wire layout).
The table is covered by the manifest signature and validated
fail-closed at the load gate, so a malformed entry never reaches the
matcher.

A bind-table entry matches a node when its `HwMatchKey` matches one of
the node's match keys (`HwMatchKey::matches`) — same kind first, then:

* a `Compatible` key matches byte-for-byte;
* a `Virtio` key matches on device id;
* a `Pci` / `Usb` key matches on the class code, and on each of
  `vendor` / `product` either *exactly* or as a **wildcard** when the
  **bind** key leaves that field `0` — so a generic class driver (an
  xHCI host, an HID boot keyboard) binds without hard-coding a device
  id, while a vendor-specific driver still names an exact id and, with a
  higher `priority`, outranks the generic one. Widening is only ever
  requested by the bind key (which is signed); a discovered node can
  never force a broader match (fail closed, `AGENTS.md` §5.4);
* an `Sdio` key matches as those do but must name its vendor: it carries
  no class, so a vendor wildcard would bind its driver to every card.

Drivers declare their canonical bind tables as a `pub const BIND_KEYS`
in the driver crate (e.g. `tairix_drv_bus_pcie_brcm::BIND_KEYS`,
`tairix_drv_bus_usb::BIND_KEYS`, `tairix_drv_input_usb_hid::BIND_KEYS`) —
the single source of truth the signed-manifest bind table is authored
from (`AGENTS.md` §18.3). A key that names its part itself carries
`EXACT_BIND_PRIORITY`, one that names a class of devices `CLASS_BIND_PRIORITY`
below it, both `tairix_abi`'s. A `compatible` key in one is written
`tairix_abi::compatible_key!(b"…")`, made in const evaluation, so a string
too long for a key fails the build rather than a run.

The resolution across drivers is deterministic (`AGENTS.md` §18.3):

* the candidate holding the **strictly highest** matched priority
  binds the node;
* an unbroken tie between two *distinct* candidates is a packaging
  defect: the node is refused a binding and the defect is audited —
  never a coin-flip;
* ties *within* one candidate's own table are harmless (the same
  driver binds either way);
* a node matching no candidate is left **unbound and logged** — never
  an error and never a panic (`AGENTS.md` §18.4). A headless image
  simply leaves its display node unbound and proceeds to text login.

This resolution policy (`resolve`, `best_bind_priority`, `DriverCandidate`,
`MatchResolution`) lives in the shared **`lib/devmatch`** crate, the single
§18.3 definition. `tairix-devmgr` re-exports it unchanged, and the kernel's
in-kernel bootstrap-floor driver-candidate catalogue
(`kernel/tairix-kernel::driver_catalog` — the storage floor only, §18.6, see
[the user-space driver chain](#the-user-space-driver-chain)) resolves against the same crate — the
kernel cannot depend on the `userland/*` device manager (`AGENTS.md` §17.4),
so the policy is shared, never duplicated (§2.2).

## Public surface

```rust
use tairix_devmgr::{DeviceManager, DriverCandidate, DriverLoader};

fn autoload_at_boot(deps: &mut ServiceDeps) {
    let candidates: &[DriverCandidate<'_>] = &deps.catalog; // path + decoded bind table
    let manager = DeviceManager::new(&deps.audit_sink);     // impl tairix_log::Sink
    let report = manager.autoload(
        &deps.hardware_tree, // &[tairix_abi::HwNode]
        candidates,
        &deps.caller_caps,   // must hold CAP_DRV_LOAD for loads to pass
        &mut deps.loader,    // impl DriverLoader over the drvhost gate
    );
    // report.bindings / report.unbound / report.ties_rejected /
    // report.load_failures summarise the walk.
}
```

`DeviceManager::autoload` walks the tree in order, resolves each
non-root node as above (the root's keys, a device tree's root `compatible`,
name the board and no driver binds them), and loads the winning driver once **per
node** — each load spawns its own driver instance holding exactly that
node's resource grants, so two identical devices (a virtio keyboard
and a virtio mouse, say) each get a live instance rather than the
second being bound in name only. A load refusal fails only its node,
closed (`AGENTS.md` §5.4); the walk continues so one bad image cannot
block boot.

### The `DriverLoader` seam

The §17.4 layering keeps `tairix-devmgr` on `lib/*` only, so the load
*mechanism* sits behind the `DriverLoader` trait:

```rust
pub trait DriverLoader {
    fn load(
        &mut self,
        path: &str,
        resources: &[HwResource],
        caller_caps: &CapabilitySet,
    ) -> Result<DriverHandle, Errno>;
}
```

The device manager forwards the **matched node's** `HwResource`
requests (`HwNode::resources`) verbatim to the loader, so the load
mechanism can mint the loaded driver exactly the device-resource grants
its node exposed and nothing more (`AGENTS.md` §18.3 — a loaded driver
receives only the resources its matched node requested). The resources
originate kernel-side, from the discovered hardware tree, never from an
untrusted caller (§4 — no ambient authority); the device manager only
forwards them.

The deployment's integration point implements `DriverLoader` over the
[driver host](./host.md)'s `Host::load` pipeline (mapping `HostError`
via `as_errno`), so every load still passes the full §8 gate —
signature verification, `CAP_DRV_LOAD` / `CAP_DRV_KERNEL` checks, and
the spawner hand-off. The device manager never inspects or bypasses
those checks, and it never re-parses image bytes: candidate bind
tables arrive already decoded (fail-closed) by the gate's own
`ParsedImage::decode_bind_table`.

The production process-spawning integration point is
`tairix_kernel::driver_spawn_loader::SpawnDriverLoader`: it runs the
signed `Host::load` gate on the discovered `kind = UserSpace` image and
then spawns the verified payload into its own process through the
architecture `DriverProcessSpawn` seam, minting the new process one
grant per `resources` entry via `KernelSpawnCtx.grants` (the kernel's
own discovered requests, §18.3). The
`tests/integration/driver_stub_vertical` verticals prove the full
`autoload` → signed gate → spawn → grant-delivery path on every port, a
virtio node standing in for a real controller.

### Recursive, user-space discovery (`hw_emit_node`)

Discovery does not stop at the nodes the kernel's boot-time walk produced. A
**bus** driver — a PCIe root complex, a USB host — runs in user space too (§4),
enumerates the devices behind it, and publishes each as a child node into the
live hardware tree through the `hw_emit_node` syscall (no. 37, gated on
`CAP_HW_EMIT`; the rt-backed `DriverHost::emit_node`). That bumps the tree
generation, the reactive `devmgr` loop re-reads and re-matches, and the child's
driver is autoloaded in turn — so the *set of loadable drivers* and the *device
topology* both grow at runtime, never from a compiled-in list (§18, §18.6). The
kernel admits a published node only when every `HwResource` it requests is
covered by one of the **emitting driver's** own minted grants
(`HwResource::covers`): a bus driver can hand a child only authority it already
holds, so the recursion can never escalate privilege (§4 — no ambient authority;
§18.3). Coverage is decided per resource kind: an `Mmio`/`Port`/`Irq` window or
line range must begin in, and lie wholly inside, a grant of the same kind, one
of no length included; a region or an endpoint is covered by a grant of that id
alone; a `Dma` constraint may be no wider; a translated `Dma` window and a
`BusWindow` sub-window must each lie inside the parent's CPU side and keep its
exact CPU↔bus translation. The one cross-kind rule is the central PCI(e) case: a
host bridge holds its outbound window as a `BusWindow` grant and authorises
every CPU access within it, so it covers a child device's register **BAR** — an
`Mmio` window the bridge's enumeration has already resolved to a CPU-physical
address *inside* that outbound window. The bootstrap floor (§18.6) seeds only
the first nodes needed to reach the driver store; everything below a discovered
bus is published by that bus's user-space driver.

The kernel publishes one kind of node itself: for each volume it serves, a
`tairix,volume-<format>` node carrying the one `Volume` resource the format's
driver is granted ([Volumes served from user space](../filesystem/served.md))
— a removable volume's under the storage node the volume manager was loaded
for, a disk image's under the kernel's own image-volumes node, which no
driver binds ([Disk images](../filesystem/images.md)). It withdraws the node
when the volume leaves, which is what unloads the driver. A disk image's node
is a principal's request rather than a device's discovery, so it is issued
its id from the lower half of the ids left once the store was seeded
(`HwTreeStore::publish_requested_child`): no id is reissued, and however fast
a principal cycles attaches, the devices and drivers keep the other half.

The kernel **owns the published node's identity** — the emitter never names
it (`AGENTS.md` §4 / §5.4 — identity is kernel-provided, never
caller-supplied). A driver builds the node's class, match keys, and resource
requests and leaves `id`/`parent` unassigned (`PciBus::describe_function`
returns a placeholder identity); on publish the kernel (1) assigns an `id` no
node has held this boot, so an id names one device for the whole boot and a
removed node never returns under its id, and (2) sets the parent to the **emitter's own
matched node** — looked up kernel-side from the calling task, recorded when
the driver was loaded for that node — so a driver can neither forge its
position in the tree nor publish a child under a node it was not loaded for.
The unique id is load-bearing, not cosmetic: the driver-store load path
resolves a matched node by its id to mint the loaded driver's grants, so a
collision would mint the wrong driver's authority. A task with no recorded
loaded node (an ordinary process, or a driver not loaded for a node) may
publish nothing — `hw_emit_node` fails closed with `PermissionDenied`.

The boot record (`tairix_kernel::unlock_service::record_boot`) resolves the
bootstrap root block binding from the collected boot tree and then moves the
tree, plus the virtual bus and the image volumes' parent node, into the
store, which keeps the kernel's only copy.
The store takes one seed per boot and refuses a tree that names an id twice or
holds a node whose id is not above its parent's — the order that lets a
removal find a whole subtree in one ascending pass. A refused seed, or no
memory to take it, leaves the inventory empty so nothing autoloads, and is
logged as `4209` `BOOT_TREE_REFUSED` carrying the `errno`.

### The order drivers load in

A load is a read, a check and a start, and the next waits for it, so what a pass loads
first decides how soon a machine can be used. A bus goes first (`Urgency::Bus`): the
devices behind it are not in the tree until it is driven, and some take their own time
to come up. An input device goes next, since a boot waits for its keyboard. Everything
else follows in the tree's order, but for displays and GPUs, which go last: the boot has
the firmware's screen until their driver is up, and it is the longest of any to load. A
supplier goes as soon as the most urgent node its links hold back, through other
suppliers or not.

A driver just loaded may reveal a device more urgent than those still in line. So before
each load after a pass's first, but for a bus's, the tree is looked at again, and one
that has moved ends the pass: the next takes the whole tree as it now stands. Each pass
loads at least one driver, so a tree that never stops moving still loads them all.

### A store still being read

Reading the store takes longer than anything the device manager does, so it does not wait
for the end of it. The kernel reads the folders of the classes a boot goes on from first,
a bus and an input device (`driver_store::is_first_folder`), before it answers anybody
and before any program is read from the disk (`AppStore::read_first`). The rest it reads
behind the first program in line, the device manager itself, and before every other
(`AppStore::read_next`), a bundle at a time between requests; a driver asked for meanwhile
goes before them all. A catalogue says whether it is of the whole store; once it would
be, the kernel advances the tree's generation, so whoever has part of it asks again.

What matches best in part of a store might be bettered by a driver still to be read. So
the catalogue adds `FIRST_FOLDER_RANK` to the priority of each key of a first folder's
driver that names its part exactly. No manifest may declare a priority that high, and a
bundle that does is left out of the store. Until the whole catalogue is there only a
match of that rank is acted on. Any other node is left undecided: nothing is loaded for
it or for whatever its driver would supply, and it is not said to have none. The rank
stays in the whole catalogue, so a node gets the same driver whenever it is matched.

### Presence: removable, settled, hot

Each node carries five presence bits, and only one is the emitter's to state:

| Bit | Set by | Meaning |
|---|---|---|
| removable | the emitter (`HwNode::set_removable`) | the device can leave a running machine: a USB device on a port its hub does not mark fixed (`PORTSC.DR` at a root port, the hub descriptor's `DeviceRemovable` map below one) |
| settled | the kernel | the node's driver has brought up what was present when it started |
| hot arrival | the kernel | the node was published under a parent that had already settled |
| driven | the kernel | a live driver holds the node: set as the kernel admits the driver, cleared with settled as its process ends |
| key source | the kernel, on its driver's word | the node's driver delivers its device's key presses to the seat |

The kernel takes its four bits back from whatever a publish carried
(`HwNode::admit_published`), so an emitter can neither forge a hot arrival nor
claim its own children settled. A node whose driver may publish (`CAP_HW_EMIT`,
or any bundle driver) is unsettled from admission; one whose driver cannot is
settled at once. The driver says it has settled with `hw_node_settle` (no. 140,
`CAP_HW_EMIT`, no arguments): the kernel marks the caller's own matched node
and bumps the generation on the edge only. A bus driver calls it after its
initial walk — xHCI once no skipped-port retry is armed — a channel driver
through `serve::publish_channels`, which settles once every channel node of
its device is published, and a driver with nothing to enumerate as it starts. A publishing
driver that never settles holds the boot's settling for the device manager's
five-second bound (`13027`).

A keyboard's driver marks its node a key source with `hw_node_key_source`
(no. 145, `CAP_INPUT_INJECT`, no arguments) once its keys reach the seat: the
USB HID driver for an interface with a keyboard application, the virtio-input
driver for a device reporting a key below the buttons. The kernel marks only a
driven node, the caller's own, and forgets the mark as that driver ends or a
successor is admitted, so it never outlives the keys it announces. A boot whose
console is fed by an input device waits for one before the Supervisor window
opens ([The Supervisor](../architecture/supervisor.md)).

The driven bit is how the device manager learns a driver ended, and the
node's ending (`HwNode::driver_ending`) how: the kernel reads the driver's exit
status as it releases the node — `clean` (it declined the node, or its device
went), `refused` (a failure a fresh instance meets again: no grants, a missing
resource, a device that would not come up, an image that would not load),
`failed` (one it may not: a service it could not stand up, a serve loop or a
device that failed while served), `crashed` (killed, or a status outside the
driver exit vocabulary) or `unloaded` — and clears it as the next driver is
admitted, with the fault-domain health the last one reported. Each mark is
keyed by the admission it was made for, so the late release of a driver that
ended frees no successor admitted since, and is held with the node itself, so
recording an admission takes no memory.

A node whose driver ended `failed` or `crashed` is reloaded once its restart
falls due (`13030` `NODE_DRIVER_RESTARTING`): 500 ms after the ending,
doubling per attempt, at most three times; a driver that served a minute
since its load has its restarts forgiven, so a fault once in a long while is
recovered from every time. Meanwhile the node holds its consumers and the
boot's settling, and the device manager's wait ends when the restart is due.
Any other ending, or a spent budget, leaves the node unbound (`13029`
`NODE_DRIVER_ENDED`, carrying the `ending` and any `restarts` spent): it is
not loaded again, holds no consumer and is not waited on.

### Readiness and device sounds

The device manager is a `ready=notify` service, so init counts it started only
once it says so, and the machine's startup sound waits on that
(`plans/SOUND.md` SND22). It says so when the whole catalogue is in hand, every node
it loaded a driver for has settled, every node held for a supplier is bound,
and no device channel is still owed to a service (`13026` `DEVICES_SETTLED`).
Each thing is waited on for at most `SETTLE_BUDGET_NS` (five seconds) and then
given up on for the boot, logged once (`13027` `SETTLE_LAPSED`), so a wedged
driver delays the start rather than stopping it.

Past that the manager cues `DeviceAttached` and `DeviceDetached` for removable
devices, once per device however many nodes it is published as, keyed by its
parent and bus address. A device arrives only as a hot arrival under a parent
already present, and leaves only from a parent still present, so a hub
unplugged with three devices on it is one sound. Departures are cued before
arrivals, and every cue is posted rather than awaited: a slow or absent cue
authority never holds the match loop.

## Audit surface

Every match, load, skip, and failure is logged through `lib/log` with
a stable event id in the device manager's reserved `13000..14000`
range (`tairix_devmgr::events`):

| Event id | Meaning |
|----------|---------|
| `13001` `NODE_BOUND` | a node was bound; fields: `node`, `path`, `handle` |
| `13002` `NODE_UNBOUND` | no driver matched; never an error (§18.4). A device a bus enumerated (a PCI, USB or SDIO identity) is reported at **`Info`** once the driver catalogue has arrived; fields: `bus`, `vendor_hex`, `device_hex`. Every other node is **`Debug`** — the routine, high-volume case (most nodes of a firmware's tree have no driver), filtered out by the default `Info` threshold so it never floods the slow diagnostic UART (§20 / §2.16) |
| `13003` `NODE_TIE_REJECTED` | unbroken highest-priority tie refused; field: `priority` |
| `13004` `NODE_LOAD_FAILED` | the load gate refused the winner; fields: `path`, `errno` |
| `13020` `NODE_LOAD_RACED_REMOVAL` | the node left the tree before its driver was admitted (`errno` `DeviceOffline`); `Info` |
| `13021` `NODE_ALREADY_DRIVEN` | another live driver already holds the node (`errno` `Busy`); `Info` |
| `13022` `NODE_HELD` | the node waits for the `supplier` its links name: in the tree and matched but not yet bound, or not in the tree; `Debug` |
| `13029` `NODE_DRIVER_ENDED` | the driver bound to the node ended and is not reloaded; fields `ending`, `restarts`; `Info` |
| `13030` `NODE_DRIVER_RESTARTING` | the driver ended `failed` or `crashed` and is reloaded after `delay_ms`, restart `attempt`; `Warn` |
| `13026` `DEVICES_SETTLED` | the hardware present at boot has settled; the manager announces its readiness |
| `13027` `SETTLE_LAPSED` | a `node`, or the `channels` hand-offs, did not settle within the budget; the boot settles without it; `Warn` |
| `13028` `READINESS_REFUSED` | the service manager did not record the announcement |
| `13010` `NETSTACK_BOUND` | a NIC's channel was handed to the network stack; fields `iface`, `node`; `Info` |
| `13011` `NETSTACK_BIND_FAILED` | the network stack refused, or could not be reached for, a NIC's hand-off or release; retried; fields `iface`, `node`, `error`; `Warn` |
| `13032` `NETSTACK_UNBOUND` | a NIC's device left the tree and the network stack let its channel go; fields `iface`, `node`; `Info` |
| `13033` `WLAND_BOUND` | a radio's control channel was handed to the wireless service under its interface's name; field `iface`; `Info` |
| `13034` `WLAND_BIND_FAILED` | the wireless service refused, or could not be reached for, a radio's hand-off or release; retried; fields `iface`, `error`; `Warn` |
| `13035` `WLAND_UNBOUND` | a radio's device left the tree and the wireless service let its control channel go; field `iface`; `Info` |

The drvhost gate's own `7000`-range records interleave with these on a
shared sink, giving audit consumers the full causal chain from match
to load decision.

The reactive `tairix_devmgr::run` loop re-reads the tree on every generation
advance (§18.4) but re-matches it only when its node ids or the supplier
roles its nodes serve changed, the catalogue just arrived, a bound driver
ended, or a restart fell due. Its channel passes run on those, on a driver
settling, and while a hand-off is outstanding: a device's channels are read
only once its driver has settled its node, since a driver publishes every
channel its device serves before it settles. It also wakes on the `Mounts`
notice, when configuration becomes readable, and on the `Services` notice,
when it reads the network, wireless and audio services' standings and offers
again everything a service is handed to each one whose incarnation moved, so a
relaunched service holds what its predecessor was handed while the others are
spared the repeats; one whose standing cannot be read is offered again, as a
relaunch would be.

### Network devices and radios

A device whose driver published a `tairix,netchan` has its newest such
channel handed to the network stack (`BindDriver`); a device that also
published a `tairix,wlanchan` is a radio. A radio's interface is named
`wlanN`, any other `netN`, each counted apart, and the name belongs to the
device for as long as it is present — a relaunched stack is handed every
channel again under the names it had. Once the stack holds a radio's
interface, its control channel goes to the wireless service
(`WlanDeviceRequest::Bind` on `WLAN_ENDPOINT`, under the device manager's
`CAP_NET_ADMIN`) under the name the stack has for it — the alias of the
`network.conf` entry that renamed it, where one did — and goes again when
that name changes. A driver that restarts publishes newer channels under the
same device, handed over under the same name; a device that leaves has each
service told to let its channel go (`UnbindDriver`, `WlanDeviceRequest::Unbind`). An id
is never reissued, so an advance that recorded only a health or settle edge,
or asked for a re-evaluation, gives the match nothing to do; a supplier that
starts serving changes no id, yet it is what releases the consumers held for
it, so that change re-matches too. A node's decision is logged only
the **first** time it is reached and again only when it *changes* (e.g.
`13002` `NODE_UNBOUND` → `13001` `NODE_BOUND` once the late-bound catalogue
arrives): the loop carries a per-node `ReportedNodes`/`NodeReport` memory,
dropped for every node that leaves the tree, so a re-match emits no record
for a settled node and the diagnostic log is never re-flooded with identical
lines (`AGENTS.md` §20 / §2.16). An unbound node is thus *logged*, not
re-logged.

That late-bound catalogue arrival is the loop's own guarantee. The kernel serves the
store endpoint only once the boot floor has the system volume up, so a fetch issued before
then fails (logged `13005` `DRIVER_STORE_UNAVAILABLE`). It advances the tree's generation
when it begins to serve and again when it has read the whole store, but while the whole
is not in hand the loop also waits under a bounded deadline (`tairix_devmgr::service`'s
`DEFERRED_RETRY_NS`) and asks again; after that the wait is indefinite, so the steady
state takes no wakes. A loop that waited for a generation that never came parked the
device manager for the rest of the boot on a platform whose tree is enumerated once, and
autoloaded nothing (`plans/OPEN-DEFECTS.md` D76).

The `NODE_UNBOUND` decision about a node no bus enumerated is additionally
logged at **`Debug`**
(unlike the `Info` `NODE_BOUND` / `Warn` tie / load-failure decisions), so on
a default-`Info` boot the unbound nodes are dropped in O(1) by the level
filter *before* any `log_emit` syscall and never reach the serial line at
all — even on the first pass. On a real Raspberry Pi the firmware device tree
has ~120 nodes, almost all driverless; emitting one `Info` line each over the
flow-blocked debug UART (~116 ms/line) once delayed the `ARXFS
passphrase:` prompt by tens of seconds by starving the keyboard report pump. The unbound
fact still *has* a stable id and is emitted whenever the device manager runs
below `Info`, satisfying §18.4 without the boot-time flood (§20 / §2.16) — but
a shipped system offers no way to put it there: a service's threshold is
process-local and only its own host tests lower it (`plans/OPEN-DEFECTS.md`
D97).

## Match-key emission

On aarch64 the match keys arrive through the **generic** hardware-tree
walk in `kernel/arch/aarch64::platform`: every `compatible`-carrying
device-tree node is emitted with its compatible strings as match keys
(devicetree most-specific-first order) and its translated `reg` /
`interrupts` as resource requests — no per-device recognition list
exists to grow (see [aarch64 platform
discovery](../platform/aarch64.md#platform-discovery-hardware-tree)).

An `interrupts` specifier is emitted as the **global GICv2 INTID** a driver
binds, not the type-relative device-tree cell: an SPI is offset by 32 and a
PPI by 16 through the one shared decoder the boot path itself uses, so a
driver that parks on its granted line waits on the interrupt its device
actually raises. A specifier this GICv2 port cannot represent (a GICv3-only
extended-SPI binding) is dropped rather than guessed at.

Each register window carries its entry in the node's `reg-names`
(`HwResource::mmio_named`), so a driver of a device with several windows finds
each by name (`tairix_abi::driver::named_register_window`) rather than by an
order nothing guarantees. The name rides in a field coverage does not compare,
so a named window authorises exactly what the unnamed one would; a name longer
than eight bytes leaves its window unnamed. A node carries up to thirty-two
resources (`HW_NODE_MAX_RESOURCES`), enough for the largest device described
whole: an HDMI controller's ten windows, six interrupt lines, four clocks,
reset, DMA line and DDC bus.

Each `Irq` resource carries the specifier's position in the node's
`interrupts` list (`HwResource::interrupt_position`), because a binding
names each interrupt by where it sits. Two entries sharing one line stay two
resources, so a driver still learns which of its channels share it, and a
dropped specifier shifts no other entry's position.

A specifier is mapped only when the node's **effective interrupt parent**
is the port's root controller (the GIC, the PLIC). The parent is the node's
own `interrupt-parent`, else the one its tree parent hands down, where a node
carrying `#interrupt-cells` hands down itself (Devicetree Specification v0.4
§2.4). A node wired to any other controller
carries none of its specifiers, because they are numbers in that
controller's space, and a tree that names no parent at all maps nothing.

The generic DMA binding is read for every FDT port. A node with
`#dma-cells` is classed `Dma` and carries the DMA `LinkDuty` naming its
endpoint, with the channel mask the tree states, and one `Dma` window per
window every bus between it and the root composes to through its
`dma-ranges`, carrying the bus address it starts at. A window is flagged
`HwResource::DMA_TRANSLATED`, because its bus address may be `0`: an
unflagged `Dma` resource is a plain addressing limit, whose length is the
largest buffer rather than a window's extent. Every `Dma` resource also
states whether its master snoops the CPU's caches
(`HwResource::DMA_SNOOPED`, read as `HwResource::dma_coherence`): what
`dma-coherent` or `dma-noncoherent` says on the node or the nearest node
above it, else the architecture's convention (Arm's that a master does not,
RISC-V's that it does), and on x86 that every master does. A child a bus
driver publishes inherits it, because its `Dma` grant must carry its
parent's flags to be covered. A bus declaring no `dma-ranges` passes
addresses through, as one declaring an empty property does. A translation
unit is granted at most one unflagged `Dma` window, since what it walks and
writes is named by physical address: unbounded where no bus on the way moves
or bounds an address, else bounded at the end of the memory from address `0`
its buses pass unchanged, however their windows abut or overlap, and none
where they pass none of it — a bus moving or raising address `0` — or one
states a malformed property, so the unit is not taken over. Each entry
of a consumer's `dmas`
becomes a DMA `LinkRequest` naming its controller's endpoint, the specifier
(up to two cells), the entry's position, and its `dma-names` string. The
[DMA-engine class](dma.md) page covers both.

The generic clock binding is read the same way (`plans/SUPPLIERS.md` SL1): a
node with `#clock-cells` carries the clock `LinkDuty` naming its endpoint, and
each entry of a consumer's `clocks` becomes a clock `LinkRequest` paired with
its `clock-names` string — except an entry naming a `fixed-clock`, which no
driver serves, so its rate rides on the consumer as a `FixedClockRate` fact.
An entry naming a node no consumer may use is framed and skipped, so the
entries after it still resolve. A `simple-audio-card` describes links rather
than a device: each link it states, on the card itself or in a `dai-link`
sub-node, gives its CPU interface node a codec `LinkRequest` to the codec node,
whose selector carries the framing, which side drives the bit and frame
clocks, which runs inverted, and the interface on each side, and gives the
codec node the codec `LinkDuty`. As in Linux's binding, a link naming no
master by phandle is the legacy form, and its codec sub-node's own
`bitclock-master`, `frame-master` and inversion flags count.

A link supplier's endpoint is bindable only by the holder of its node's
duty, whatever the role. While it is bound the node states that it serves
that role (`HwNode::serves`): the kernel records it from the endpoint
registry each time the endpoint is bound or unbound, and bumps the tree's
generation so `devmgr` reacts.

`devmgr` holds a node whose links name a supplier not yet serving: one in the
tree that a driver matches, that does not serve the link's role, whose load
was not refused and whose driver has not ended, or one not in the tree at
all. A supplier counts once
it serves rather than once its driver is loaded, so a consumer never calls an
endpoint its supplier has yet to bind. A supplier no installed driver serves
— a clock the firmware owns — holds nothing, or its consumers would wait
forever, and neither does a link that closes a cycle: a clock controller fed
by a PHY whose own clocks it makes would otherwise wait on the PHY while the
PHY waits on it. As with Linux's device links, the links within a cycle
order nothing and its members load together; a link leaving the cycle still
holds. A supplier may sit later in the tree than its consumer, so a pass that
decided something — bound a node, or found its load refused or its driver
ended — is followed by another, and a supplier that
vanishes takes its bound consumers down before itself (`NODE_HELD`,
`13022`).

Further facts ride on a node when its tree declares them, so a user-space
driver learns them from discovery rather than a board constant. A master's
**DMA windows** are read from the `dma-ranges` of its buses composed to the
root (Devicetree Spec v0.4 §2.3.9 puts the property on the bus, not on the
mastering device): the memory from zero they pass through unchanged is one
plain bound, which a device a translation unit confines can carve under, and
every other window is a translated grant (`fdtwalk::reach_grants`). A network
node's **link-layer address** is read from the standard `mac-address` /
`local-mac-address` ethernet-controller binding, the only place a SoC MAC
like the BCM2711's GENET publishes its factory address. An I²C controller's `clock-frequency` becomes its **bus speed**, and
a node carrying `wifi-2.4ghz-coexistence` states **radio coexistence**: an
HDMI transmitter on that board keeps its TMDS clock clear of the 2.4 GHz
band its harmonics would otherwise land in. An SD host whose `vqmmc-supply`
and `vmmc-supply` are regulators on lines the platform firmware switches
states its **I/O rail** and **power rail** (`HwNode::io_rail`,
`HwNode::power_rail`): each rail's line, the level each signalling voltage
selects or the level that powers the card, and the settling, start-up and
off-on times its regulator declares. Only discovery states the two, since the
firmware switches a line only for the driver of the node that names it.

Some facts are discovery's alone, and a node a driver publishes carrying any
of them is refused (`HwProperty::discovery_only`): **kernel-driven**, on a
device the kernel programs itself (an interrupt controller); **console host**,
on the display engine the kernel's framebuffer console is shown on, whose
driver alone may host the console on memory the kernel allocates
(`console_adopt`); the header lines a board lends its system services; the
zone a temperature sensor measures and its calibration; and an SD host's
rails.

## The user-space driver chain

The Pi-4 USB input chain is **entirely user space** (`plans/PI.md` P10 D5d):
the boot walk seeds the discovered `brcm,bcm2711-pcie` root complex and
VideoCore mailbox nodes, and `devmgr` autoloads the signed `/System/Drivers/`
bundles against them — the PCIe root-complex driver binds the bridge and emits
the VL805 PCI function, the VL805 driver reloads the controller firmware over
the mailbox and emits the `usb,xhci` node, the xHCI host-controller driver
binds that and emits one node per USB interface, and the class drivers bind
those. Nothing of the chain is compiled into the kernel: the in-kernel
driver-candidate catalogue (`kernel/tairix-kernel::driver_catalog`) is the
storage **bootstrap floor only** — the block drivers that must be up before
the signed store is reachable (§18.6), each declared by its own `Floor.toml`
and gathered by the kernel's build
([the bootstrap floor](block.md#discovery-and-the-bootstrap-floor)). Hot-removal runs the
same path in reverse: a bus driver retires a vanished device's node and its
subtree with `hw_remove_node` (the mirror of `hw_emit_node`, ownership-checked
and fail-closed), and the `devmgr` reaction to the generation bump unloads the
driver bound to it at once, since the node's id is never reissued
(`plans/USB.md` U1, U5), before it loads a driver for any node the same
reaction found — so a device replugged between two reactions never has its old
and new driver running together. The kernel does not wait for the unload: the removal
itself revokes every grant the subtree conferred, from its drivers and from
whatever they delegated to, releasing their interrupt bindings and unmapping
their register windows on every CPU before it returns, so a driver still
running reaches nothing of the vanished device. Shared regions the subtree
conferred stay mapped where they are but are retired, so none ever reaches
another device's driver, and a bus driver gives each node it publishes a fresh
one ([the syscall reference](../architecture/syscalls.md)).
