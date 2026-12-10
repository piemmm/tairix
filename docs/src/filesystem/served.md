# Volumes served from user space

Every filesystem on removable media or in a disk image — ARXFS, ext2/3/4,
FAT32, ADFS, AmigaDOS, ISO 9660 and UDF — runs in a user-space driver
process, not in the kernel
(`plans/FSSERVE.md` FSS5). The kernel keeps only the drivers of the volumes it
boots from: ARXFS for the root and `/System`, FAT32 for the boot partition. A
format the kernel has never heard of is served by shipping its driver bundle.

## What stays in the kernel

The disk stack: the block-service client, the device's cache, the
uncommitted-write journal, the surprise-removal transitions and the verified
re-insert replay ([Storage namespaces](./drives.md) §10). A driver never sees
the device, its partition table or a sibling partition: it reaches only its
own volume's extent, through the volume grant, in whole blocks, with every
write passing through the journal exactly as an in-kernel driver's did.

The kernel names the volume. Its identity, the family of its format and its
catalog name come from the kernel's own probe (`lib/fsprobe`) and the volume
manager's request, never from the driver, so no driver can claim another
volume or present itself as a different format. A driver may ask for read-only
— and an ISO 9660 driver always does — but never for writes the device or a
re-insert's conflict forbids.

## Attach and serve

1. The volume manager asks for the attach (`volume_attach`), as for any
   volume. The kernel connects the device, windows the extent, recognises the
   volume, reserves its catalog name, and builds the served volume: the object
   the grant names.
2. The kernel publishes a volume node under the storage node the volume
   manager was loaded for: class storage, compatible
   `tairix,volume-<format>`, one `HwResourceKind::Volume` resource. Nothing is
   mounted yet (`fs.serve.awaiting`).
3. `devmgr` matches the node like any other and loads that format's bundle
   (`/System/Drivers/filesystem/<format>/Run`) holding exactly the node's
   grant. Its capabilities are `CAP_FS_SERVE` and `CAP_LOG_EMIT`; it needs no
   endpoint or shared-memory authority, because the kernel makes both for it.
4. The driver describes its volume (`volume_ctl`), opens the format, and
   offers it (`volume_serve`). The kernel makes its endpoint and data window,
   builds the proxy, mounts it at `/Storage/<name>` with the removable-media
   flags (`noexec`, plus `ro` when the device, a conflict or the driver says
   so), and publishes its identity (`fs.hotplug.root_added`). A format the
   driver cannot open is refused with its reason, and the volume is retracted
   (`fs.serve.refused`).

The protocol is [`fsserve-v1`](../abi/fsserve.md).

## A served volume in use

The proxy is one more filesystem driver in the mount registry, so a served
volume keeps everything a removable volume had: the kernel's cache in front of
it, the directory-watch feed, per-mount serialisation, and for FAT32, ADFS,
AmigaDOS, ISO 9660 and UDF the storage-group identity map. Every call waits only while
the driver is answering or working on its volume; a driver that does neither
for ten seconds has stopped, and the call is abandoned. A kill abandons a call
too (`Errno::Interrupted`). An abandoned call leaves the window quarantined
until a `Release` round trip proves the driver done with it; an abandoned
pin, unpin or release of every pin is not withdrawn but waited out before the
next call, and a pin the driver turns out to have granted is let go, so the
kernel never loses count of a hold. A driver once found stopped fails each
later call at once until it shows life again.

A driver that batches commits (ARXFS, ext4) holds its open transaction in its
own process, bounded by the machine's memory and its pressure band, and
publishes it on its own commit timer. A driver holding decoded state to make
later reads cheaper — the archive driver's decoders and resume places — gives
back what the band no longer leaves it when its process is told the band
changed (`FilesystemRead::relieve`). A descriptor's last release is handed
over by the next operation on the volume, the close that dropped it, or a
sync, which hands them over before it flushes; never by the kernel's
write-back flusher, which serves every volume and so never waits on a
driver. Every reply says whether the driver holds unpublished
writes. A time change is one `SetTimes` call, the driver fitting each
instant to what its format holds and answering whether it kept them exactly.

## Retitling

A volume's title is its driver's to write (`SetLabel`) and the kernel's to
allow ([Storage namespaces](./drives.md) §8). The kernel holds the volume
against every other operation while the driver writes the title and flushes
it, lists the new title once the driver holds it, and audits each decision
(`fs.volume.retitled`, `fs.volume.retitled_refused`). The volume keeps its
key, its identity and its catalog name while it stays attached.

## When things go

- **Detach.** The kernel hands the driver the releases waiting, flushes
  through the proxy, commits the device, unmounts, and puts the fail-closed
  stand-in in the driver's place; then it retires the served volume,
  withdraws the node (so `devmgr` unloads the driver), and unregisters and
  unpublishes the volume. A volume no driver serves has no filesystem state
  to flush. A plain detach is refused while a descriptor holds one of the
  volume's nodes; a force detach has the driver let every hold go first.
- **Unplug.** The surprise-removal transitions apply unchanged; writes the
  driver reported unpublished count as lost. The node and the served volume
  go with the device.
- **Driver lost.** The stand-in answers every call, the mount reports
  `Recovering`, and the node stays published, so the driver `devmgr` restarts
  serves the same volume again (`fs.serve.lost`, then `fs.serve.resumed`).
  Writes it held unpublished are lost with it, and the record says so. Its
  holds go with it too: a descriptor held across the loss answers the device
  fault while the volume waits, and stale once the restarted driver serves it.
- **Re-insert.** The retained writes are replayed at the block layer, then a
  fresh served volume and node are published; the stand-in answers the mount,
  under its new posture, until the new driver serves it. A medium its device
  does not prove the volume's own is served read-only with the writes held
  until it is answered for ([Storage namespaces](./drives.md) §8).
  The driver serving it is then let go before the medium is written or the
  writes given up, and the volume is served afresh the same way.
- **Refusal of a conflicted re-insert.** A volume whose non-mutation could not
  be proven keeps its retained set for the audited force-unmount, so a driver
  that will not serve it leaves it mounted read-only behind the stand-in
  rather than retracted.

## Events

| Id   | Name                     | Meaning |
|------|--------------------------|---------|
| 4219 | `fs.root.twin_attached`  | attached beside a volume of its identity, under a key and a name of its own |
| 4220 | `fs.volume.retitled`     | retitled, carrying its catalog name and the authority (`cause`: `owner`, `mount_authority` or `seat`) |
| 4221 | `fs.volume.retitled_refused` | a retitle was refused (`cause`: `not_owner`, `no_mount_authority`, `root_not_writable`, `root_unreachable`, `volume_busy`, `volume_unserved`, `read_only`, `untitled_format`, `share_titled_by_server`, `system_volume`, `identity_not_attached`, `title_refused`, `flush_failed`) |
| 4192 | `fs.serve.awaiting`      | attached, its node published for its driver |
| 4172 | `fs.hotplug.root_added`  | first served, mounted and published |
| 4193 | `fs.serve.resumed`       | served again after a lost driver or a re-insert |
| 4194 | `fs.serve.refused`       | not served (`cause`: `driver_refused` or the kernel's refusal); retracted, or kept when conflicted |
| 4195 | `fs.serve.lost`          | its driver is gone (`cause`: `unpublished_writes_lost` or `nothing_unpublished`) |
| 4237 | `fs.hotplug.reinsert_unconfirmed` | proven unmutated on a device that does not prove it the volume's own; served read-only, its writes held for the seat's answer |
| 4238 | `fs.hotplug.replay_answered` | the seat's answer carried out (`cause`: `written` or `discarded`, with the byte count) |
| 4239 | `fs.hotplug.replay_refused` | an answer refused, nothing written or given up (`cause`: `not_at_seat`, `identity_not_attached`, `not_awaiting_answer`, `volume_busy`, `registry_full`, `device_gone`, or why serving it again failed) |

## Network volumes

A network filesystem server (`smbfs`, `plans/SMB.md`) serves volumes the
kernel never probes: an SMB share has no device. The server offers each one to
the principal that asked for it (`fsserve_offer`), and that principal attaches
it (`fsserve_attach`), so the authority to show it — privately, to the storage
group, or as an explicit owner and modes — is judged against the real caller
([`fsserve-v1`](../abi/fsserve.md#network-volumes)).

What differs from a removable volume follows from other writers changing it:

- **Uncached.** No `CachedFs` stands in front of it and it has no
  directory-watch feed: the server caches under its own coherence protocol
  (SMB leases).
- **Lanes.** Several one-call proxies serve it at once, each over its own span
  of the window, so a slow call holds up no other caller.
- **Liveness.** The server touches no volume grant, so it says it is alive
  (`fsserve_ctl(Alive)`) while it works on the calls it holds.
- **Presented whole.** Every node is shown as the presentation says, whatever
  owner the server claims to record: a server's owners are no principal of
  this machine, and a server never shows a node to anyone the presentation
  does not.
- **Identity.** Derived by the kernel from the server's attested application
  identity, the principal and the offer's key; the mount listing reports the
  volume's owner and its class (`VolumeClass::Network`).
- **Name.** The catalog name the attach chose, exactly, or with none the
  first free one the naming policy gives the label the server offered — a
  share's own name — else the source, else `network_<fingerprint>`
  ([block devices](../drivers/block.md)). A name refused, or a target, is
  answered as such and leaves the offer to be attached again.
- **Abandoned offers.** An offer is for the program that asked the server
  for it, and the kernel admits that process's attach alone; when that
  program ends first, the server abandons the offer
  (`fsserve_ctl(Abandon)`). The kernel retires it at once if nothing holds
  it, or as an attach holding it lets go without taking it; an offer
  attached already stays.
- **Owner detach.** Its owner detaches it without `CAP_FS_MOUNT`. A volume
  whose server withdraws it or dies leaves the namespace at once, unless the
  server held writes it had not published; that one stays `UnavailableLost`
  until its owner detaches it with `force`, or with `DetachMode::Lost`, which
  forces only a volume still lost. A plain detach is refused `Busy`
  while an image volume's file lies on it, a forced one detaches those images
  first, and however the volume leaves, the images on it leave with it
  ([Disk images](./images.md)).

| Id   | Name                       | Meaning |
|------|----------------------------|---------|
| 4300 | `fs.network.offered`       | a server offered a volume to a principal |
| 4301 | `fs.network.attached`      | its principal attached it (`cause`: the presentation) |
| 4302 | `fs.network.attach_refused` | an attach was refused (`cause`: `presentation_refused`, `name_reserved`, `name_in_use`, `target_refused`, …) |
| 4303 | `fs.network.detached`      | detached (`cause`: `clean`, `forced`, or `forced_unflushed` when a flush was given up) |
| 4304 | `fs.network.detach_refused` | a detach was refused (`cause`) |
| 4305 | `fs.network.retired`       | its server withdrew or abandoned it, or was lost (`cause`, `outcome`) |
