# TAIRiX /'taɪ.rɪks/ - An exploration of practical operating system design

A security-first, multi-user, multi-core operating system written in Rust,
targeting bare-metal x86_64, AArch64, RISC-V 64, and the browser via wasm32. TAIRiX is _not_ Linux.

This file is intentionally brief. Authoritative documents live alongside the
code:

- [`AGENTS.md`](./AGENTS.md) — binding engineering charter.
- [`PLAN.md`](./PLAN.md) — staged delivery plan.
- [`docs/`](./docs) — long-form architecture, security, and platform book
  (built with mdBook).

## Status
**Work in progress.** - There is a long way to go before this project is ready
for prime time, if it ever will be. <span style="color:red">**Do not expect anything to work yet, Do *not* use it.**</span>

## Screenshots

Here are some screenshots of TAIRiX running, showcasing the current state of the project 
<table>
  <tr>
    <td align="center"><a href="docs/screenshots/desktop-login.png"><img src="docs/screenshots/desktop-login.png" alt="Desktop Login" width="240"></a><br><sub>Desktop Login Screen</sub></td> 
    <td align="center"><a href="docs/screenshots/basic-desktop.png"><img src="docs/screenshots/basic-desktop.png" alt="Basic desktop" width="240"></a><br><sub>The desktop</sub></td>
    <td align="center"><a href="docs/screenshots/filemanager.png"><img src="docs/screenshots/filemanager.png" alt="File manager PoC" width="240"></a><br><sub>File manager PoC</sub></td>
    <td align="center"><a href="docs/screenshots/switchboard.png"><img src="docs/screenshots/switchboard.png" alt="Switchboard" width="240"></a><br><sub>Switchboard (task&nbsp;manager)</sub></td>
</tr>
  <tr>
    <td align="center"><a href="docs/screenshots/transparency-blur-compositor.png"><img src="docs/screenshots/transparency-blur-compositor.png" alt="Compositor with transparency/blur support" width="240"></a><br><sub>Compositor with transparency/blur support</sub></td>
    <td align="center"><a href="docs/screenshots/boot-filesystem-unlock.png"><img src="docs/screenshots/boot-filesystem-unlock.png" alt="Boot: encrypted filesystem unlock" width="240"></a><br><sub>Encrypted root unlock</sub></td>
    <td align="center"><a href="docs/screenshots/user-login.png"><img src="docs/screenshots/user-login.png" alt="User login" width="240"></a><br><sub>User login</sub></td>
    <td align="center"><a href="docs/screenshots/booted-and-logged-in.png"><img src="docs/screenshots/booted-and-logged-in.png" alt="Booted and logged in" width="240"></a><br><sub>Logged in</sub></td>
   </tr>
<tr>
    <td align="center"><a href="docs/screenshots/supervisor.png"><img src="docs/screenshots/supervisor.png" alt="Supervisor system monitor" width="240"></a><br><sub>Supervisor preboot monitor</sub></td>
    <td align="center"><a href="docs/screenshots/top.app.png"><img src="docs/screenshots/top.app.png" alt="The top app" width="240"></a><br><sub>top app</sub></td>
    <td align="center"><a href="docs/screenshots/japanese-text.png"><img src="docs/screenshots/japanese-text.png" alt="Japanese text support" width="240"></a><br><sub>Japanese text</sub></td>
    <td align="center"><a href="docs/screenshots/system-monitor.png"><img src="docs/screenshots/system-monitor.png" alt="The sysmon system-monitor app" width="240"></a><br><sub>sysmon app</sub></td>
</tr>
</table>

## Feature / architecture support

Per-architecture state of features whose support varies by target. Legend:
`✓` implemented · `◐` in progress · `▢` planned · `—` not applicable.
Architecture-neutral subsystems (kernel core, scheduler, IPC, capabilities,
filesystems, userland, desktop) are tracked in [`PLAN.md`](./PLAN.md) and,
for filesystems, the feature section below.

| Feature | x86_64 | aarch64 | riscv64 | wasm32 |
| --- | :-: | :-: | :-: | :-: |
| Boot + early console | ✓ | ✓ | ✓ | ✓ |
| RAM self-test, before memory is first used | ✓ | ✓ | ✓ | — |
| Hardware discovery | ✓ ACPI | ✓ FDT | ✓ FDT | ✓ host |
| MMU / paging | ✓ | ✓ | ✓ | — |
| Context switch | ✓ | ✓ | ✓ | — |
| Interrupts + timer | ✓ | ✓ | ✓ | ✓ |
| SMP bring-up | ✓ | ✓ | ✓ | ✓ |
| Heterogeneous CPUs (big.LITTLE / hybrid) | ✓ CPUID | ✓ FDT | ▢ | — |
| Cache-aware scheduling (LLC-aware) | ▢ | ▢ | ▢ | — |
| Cross-CPU TLB shootdown | ✓ | ✓ | ✓ | — |
| Address-space tagged TLB (PCID / ASID) | ✓ | ✓ | ✓ | — |
| Syscall entry | ✓ | ✓ | ✓ | ✓ |
| User-mode execution (ring 3 / EL0 / U-mode) | ✓ | ✓ | ✓ | — |
| Threads within a process (`thread_create`, futex) | ✓ | ✓ | ✓ | — |
| Advisory byte-range file locking (`fs_lock`, description-owned) | ✓ | ✓ | ✓ | ✓ |
| Directory change watches (`fs_watch`, kernel-paced, live listings) | ✓ | ✓ | ✓ | ✓ |
| Multi-core software compositing (banded composite + blur) | ✓ | ✓ | ✓ | — |
| Desktop layer surfaces (`CAP_DESKTOP_LAYER`, shaped hit test) | ✓ | ✓ | ✓ | — |
| C-callable ABI (`abi-v1`, non-Rust) | ✓ | ✓ | ✓ | — |
| Machine power-off / restart (`system_power`) | ◐ restart | ✓ PSCI | ✓ SBI | — |
| Side-channel mitigation | ✓ | ✓ | ✓ | ✓ |
| Memory tagging (software UAF floor) | ✓ | ✓ | ✓ | ✓ |
| Kernel CSPRNG seeded at boot (mixed with jitter + boot seed) | ✓ RDSEED/RDRAND | ✓ RNDR | ✓ boot seed | ▢ host import |
| Fatal kernel-fault report (registers, backtrace, stop-the-world) | ✓ | ✓ | ✓ | — |
| Fault report with no handler installed (trap table armed at boot entry) | ✓ | ✓ | ✓ | — |
| Interactive-stall report (frame budget + user backtrace, debug) | ✓ | ✓ | ✓ | ▢ |
| CPU frequency scaling (governor + mechanism driver) | ▢ | ✓ firmware | ▢ | — |
| Live core-frequency measurement (`cpu MHz`) | ✓ APERF | ✓ PMU | ✓ cycle | — |
| Runtime CPU-feature dispatch (CRC-32C accel) | ✓ SSE4.2 | ✓ crc32c | — baseline | — baseline |
| Runtime CPU-feature dispatch (page-zero accel) | ✓ ERMS | ✓ DC ZVA | — baseline | — baseline |
| Runtime CPU-feature dispatch (hash group-scan accel) | ✓ SSE2 | ✓ NEON | — baseline | — baseline |
| Runtime CPU-feature dispatch (compositor blend, blur and row-scan accel) | ✓ SSE2 | ✓ NEON | — baseline | — baseline |
| Crypto backend availability + boot self-test (SHA-256) | ▢ soft | ▢ soft | — soft | — soft |
| Wide vector state for user space (AVX / AVX-512, SVE, V) | ✓ XSAVE | ▢ | ▢ | — |
| Framebuffer / display | ✓ virtio-gpu | ✓ | ✓ virtio-gpu | ✓ |
| Hardware-assisted scan-out (driver-allocated frames, cursor plane, hosted console) | ✓ virtio-gpu | ✓ virtio-gpu · ✓ Pi 4 HVS | ✓ virtio-gpu | — |
| Display switched off when idle (desktop screensaver, login screen) | ✓ virtio-gpu | ✓ virtio-gpu · ◐ Pi 4 engine | ✓ virtio-gpu | — |
| Desktop paced at the output's own refresh rate | ✓ virtio-gpu | ✓ virtio-gpu · ✓ Pi 4 engine | ✓ virtio-gpu | — |
| Full-screen window laid straight from its frame onto the screen (one copy), each present's fate reported | ✓ virtio-gpu | ✓ virtio-gpu · ✓ Pi 4 HVS | ✓ virtio-gpu | — |
| Native display engine (mode setting, several outputs, hotplug, HDMI 2.0 scrambling) | ◐ virtio-gpu | ◐ Pi 4 HVS + HDMI | ◐ virtio-gpu | — |
| GPU served to programs (`gpu-v1` device channel) | ✓ virtio-gpu Venus | ✓ virtio-gpu Venus · ◐ Pi 4 V3D | ▢ | — |
| A GPU's picture written straight into the window that shows it, no CPU copying it (`plans/GPU.md` GP9.17) | — | ◐ Pi 4 V3D | — | — |
| A full-screen GPU picture scanned from where it was drawn, in frames the display lends (`plans/GPU.md` GP9.18) | — | ◐ Pi 4 V3D + HVS | — | — |
| Shaders a program supplies at run time (WGSL compiled in the sandbox, SPIR-V validated and guarded, held to the software device by `gpucheck --shader` and its differential corpus) | ✓ virtio-gpu Venus | ◐ Pi 4 V3D compute, drawing | ▢ | — |
| A game's 3D view drawn by a GPU, and in software where none is served (WinterSun, `plans/GPU.md` GP7) | ▢ | ✓ virtio-gpu Venus · ◐ Pi 4 V3D | ▢ | ▢ |
| The desktop's wallpaper as a scene flown through, a GPU drawing it while every core works its sea out, and `--time` to measure a machine by it (`daymark.app`, `plans/GPU.md` GP12) | ▢ | ✓ virtio-gpu Venus · ◐ Pi 4 V3D | ▢ | — |
| Sandboxed font service (`fontd`, glyph rendering) | ✓ floor | ✓ store | ✓ floor | ▢ |
| Graphical login screen (`greeter.app`) | ◐ | ◐ | ◐ | ▢ |
| Fast user switching (concurrent desktop sessions) | ▢ | ◐ | ▢ | ▢ |
| Block storage | ✓ virtio | ✓ virtio + eMMC + USB | ✓ virtio | — |
| Networking | ◐ virtio | ◐ virtio + GENET | ◐ virtio | — |
| Wi-Fi station (`wland`, `wifi`, the desktop's Wi-Fi panel, Settings' *Wi-Fi* pane: open, WPA2- and WPA3-Personal, a private address per network) | ✓ simulated radio | ✓ simulated radio | ✓ simulated radio | — |
| Wi-Fi radio drivers (full-MAC, firmware pinned and verified at load) | — | ◐ Pi 4 CYW43455/43456 over SDIO | — | — |
| Loopback interface (`lo`: `127.0.0.0/8`, `::1`, every packet to the host's own addresses) | ✓ | ✓ | ✓ | — |
| DHCPv4 / DHCPv6 address configuration | ✓ | ✓ | ✓ | — |
| DNS name resolution, forward and reverse (`A`/`AAAA`/`PTR`) | ✓ | ✓ | ✓ | — |
| Neighbour-cache and routing-table reads (`NET_NEIGHBORS`, `NET_ROUTES`, `state:net/<iface>/…`) | ✓ | ✓ | ✓ | — |
| Path tracing (`traceroute`): hop-limited echo probes and ICMP-error delivery to them | ✓ | ✓ | ✓ | — |
| Link-local service browse, resolve, and `.local` lookup (mDNS / DNS-SD, `discoveryd`, `dns-sd`) | ✓ | ✓ | ✓ | — |
| Link-local service publication (mDNS / DNS-SD): attested, granted and owned; per-network `discovery.mode` | ✓ | ✓ | ✓ | — |
| Network map (`netmap.app`): topology, advertised services, hardware makers, passive device and OS inference | ✓ | ✓ | ✓ | — |
| Network map active reachability probing (`netmap.app`: paced ICMP echoes and TCP well-known-port checks of the attached links' hosts, posture-configurable, logged) | ✓ | ✓ | ✓ | — |
| Network clock synchronisation (`timed`, sandboxed NTP client) | ✓ | ✓ | ✓ | — |
| Machine settings changed by an elevated administrator through one service (`settingsd`), each change made to the image's defaults as they stand | ✓ | ✓ | ✓ | — |
| Civil time zones (`lib/tz`, the IANA 2026e store held to `zic`): the desktop's and login screen's clocks local, in the region's date and time formats, chosen in Settings and, for the machine, in Date & Time | ✓ | ✓ | ✓ | ▢ |
| Date & Time dialog (`datetime.app`): the clock set by hand in the machine's zone, skipped and repeated local times answered, the clock chip set with it, network time on and off, the zone's next change stated | ✓ | ✓ | ✓ | ▢ |
| Real-time clock (RTC) drivers | ✓ mc146818 | ✓ pl031 + ◐ rpi + ◐ i2c | ✓ goldfish | — |
| Temperature sensors and CPU fan control (`thermald`) | — | ◐ Pi 4 AVS + GPIO header | — | — |
| Accelerator (offload-engine) drivers | ▢ | ✓ virtio-crypto | ▢ | — |
| DMA-engine drivers (cyclic channels, `dmaengine-v1`) | — | ◐ bcm2835 | — | — |
| Interrupt controllers, chosen by discovery | ✓ IO-APIC, xAPIC, x2APIC | ✓ GICv2, GICv3 + ITS | ✓ PLIC, APLIC + IMSIC | — |
| Kernel-owned PCI host (enumeration, resources, interrupts) | ✓ MCFG, MSI-X, MSI | ✓ generic ECAM, INTx, MSI-X and MSI as ITS LPIs | ✓ generic ECAM, INTx, MSI-X and MSI into interrupt files | — |
| DMA translation units (IOMMU) | ◐ VT-d, AMD-Vi, virtio-iommu | ✓ SMMUv3, virtio-iommu | ✓ RISC-V IOMMU, virtio-iommu | — |
| Scatter-gather DMA carves on translated devices (no 32 MiB bound) | ✓ | ✓ | ✓ | — |
| Network offloads (RX/TX csum, TSO, mergeable RX, multiqueue RX) | ✓ virtio | ✓ virtio + GENET | ✓ virtio | — |
| NIC completion-interrupt masking (no per-frame interrupt storm) | ✓ virtio | ✓ virtio + GENET | ✓ virtio | — |
| Receive pre-filter (foreign traffic shed before the stack wakes) | ✓ | ✓ | ✓ | — |
| USB host controller (xHCI: enumeration, hubs, hotplug, isochronous streams) | ✓ qemu-xhci | ✓ qemu-xhci + ◐ VL805 | ✓ qemu-xhci | — |
| USB optical drives (multimedia units, sessions, removal) | ▢ | ✓ qemu-xhci | ▢ | — |
| Removable-media filesystems served from user space (`fsserve-v1`: ARXFS, ext2/3/4, FAT32, ADFS, AmigaDOS, ISO 9660, UDF) | ▢ | ✓ | ▢ | — |
| Disk images mounted for their owner (ISO 9660, UDF, FAT32, ADFS, AmigaDOS; double-click or `mount`; private; ejected, or gone with the session) | ▢ | ✓ | ▢ | — |
| Archives mounted for their owner (zip, tar plain or gzip'd or bzip2'd, gzip, bzip2, Spark, ArcFS, Acorn DFS discs, RISC OS Squash files read and written; RAR read; RISC OS attributes carried) | ▢ | ✓ | ▢ | — |
| Network shares mounted for their owner (SMB 3, always encrypted, NTLMv2; `smbfs`, `mount //host/share`, `smbtree`; private unless an administrator shares it) | ◐ | ◐ | ◐ | — |
| Folders shared with other computers (`smbd`, SMB 3, every session encrypted; sign-in opt-in per account, only on an encrypted system disk; access per folder for each account and group; off until an administrator turns it on in Settings) | ◐ | ◐ | ◐ | — |
| Input devices | ✓ virtio + ◐ ps2 | ✓ virtio + ◐ USB HID | ✓ virtio | ✓ host |
| Touch input (multitouch frames; tap, scroll and pinch gestures) | ◐ virtio | ◐ virtio + ◐ USB HID | ◐ virtio | ▢ |
| Audio playback and capture (`audiod` mixer, one path, no bypass) | ◐ virtio + USB + HD Audio | ◐ virtio + USB + HD Audio + Pi jack, I²S, HDMI | ◐ virtio + USB + HD Audio | ▢ |
| Sound files played from the command line (`play`: AU, WAV, FLAC native or in Ogg, Vorbis, Opus, and MPEG audio, chained Ogg links read in turn, decoded in the sandbox, gapless) | ✓ | ✓ | ✓ | ▢ |
| Program library launcher (search by name, purpose and folder; favourites and frequent use kept per account; fully keyboard-driven; animated, still under reduced motion) | ✓ | ✓ | ✓ | ▢ |
| Desktop music player (`music.app`: playlist, gapless, album art and tags read in the sandbox, no filesystem capability) | ✓ | ✓ | ✓ | ▢ |
| PC emulator (`PCEmulator.app`: an 8088–80186 PC/XT-class machine and its 8087 in a capability-empty worker, TAIRiX DOS on its 30 MB disk, the screen scaled sharp, raw keyboard, the mouse followed or captured, sound, a debugger) | ◐ | ◐ | ◐ | ▢ |
| TAIRiX Bridge (`TAIRiXBridge.app`: RISC OS programs on the desktop — the ARM processor, a first-party RISC OS kernel, filing systems, BBC BASIC V and VI, the VDU drivers, Draw, the Font Manager, SharedCLibrary and the sound system in a capability-empty session worker; the shared session on the RISC OS folder in Documents and isolated sessions by provenance; single-tasking screens scaled sharp or smooth, the raw keyboard, the mouse followed or captured; Debugger 2.08 and a debugger window on the session; machine mode's Archimedes under RISC OS 3.1, VIDC1's colours and MEMC's video and cursor addresses modelled and every other register refused by name, with the offer to run a program reaching for them there; `!App` folders run from the file manager and the desktop, a per-user registry of RISC OS applications for *Open With*, their resources booted at launch, and each application's chosen processor profile and machine mode; the Wimp's tasks, windows, nested windows and panes, icons, templates, error boxes, menus and icon-bar icons in the TAIRiX look, menus that scroll and interactive help to come) | ◐ | ◐ | ◐ | ▢ |
| Open Micro Emulator (`OpenMicro.app`: a library of cycle-exact BBC Micro Model B, Acorn Electron and Commodore 64 machines, the Model B's sideways RAM, the Electron's Plus 1 and the C64's true 1541 drives among them, each in a capability-empty worker; clean-room MOS, Electron OS, BBC BASIC, DFS, Plus 1, KERNAL, BASIC V2, character and 1541 DOS ROMs, and the VIM editor ROM; discs, disks and tapes read and written back and made in each machine's folder in Documents, cartridges and programs; suspend and resume, snapshots, the picture sharp or smooth, sound paced by the device) | ◐ | ◐ | ◐ | ▢ |
| Audio follows the seat (held on its frame outside the room, resumed there; recording published as a notice) | ✓ | ✓ | ✓ | ▢ |
| Sound device controls kept per room tenant (default, level, mute; devices named by location; `audioctl`) | ✓ | ✓ | ✓ | ▢ |
| Desktop sound: icon-bar volume panel and recording indicator, Settings Sound pane, Switchboard Audio pane; the user's controls remembered and restored per session | ✓ | ✓ | ✓ | ▢ |
| Desktop event sounds (`soundd`: startup, shutdown, login, logout, device arrival and departure, bell, notifications; a machine sound only from the principal that owns it) | ✓ | ✓ | ✓ | ▢ |
| A user's own event sounds (Settings' Sound Effects pane: switch, theme and one volume, and each event's sound — its theme's, a chosen file, or none — in force while their session holds the seat; a file handed over as a descriptor, never a path) | ✓ | ✓ | ✓ | ▢ |
| Production kernel binary | ✓ | ✓ | ▢ | ▢ |
| Bootable image | ▢ iso | ✓ rpi.img | ▢ | ▢ |


## Filesystem feature support

This table compares the ARXFS *design as implemented* against what each
foreign filesystem itself provides — the on-disk format and its canonical
Linux implementation for ext4/btrfs/XFS/bcachefs — **not** against TAIRiX's
interoperability drivers.
Legend: `✓` provided (optional features count) · `◐` partial ·
`▢` recognised future stage · `—` not provided.

| Feature | ARXFS | ext4 | btrfs | XFS | bcachefs |
| --- | :-: | :-: | :-: | :-: | :-: |
| TAIRiX driver | ✓ native | ✓ read/write, journaled | — | — | — |
| Long file names (255 bytes) | ✓ | ✓ | ✓ | ✓ | ✓ |
| POSIX owner / mode / ACL | ✓ | ✓ | ✓ | ✓ | ✓ |
| Per-inode capability gate | ✓ | — | — | — | — |
| 64-bit ns timestamps (pre-1970 / post-2038) | ✓ | ✓ | ✓ | ✓ | ✓ |
| Encryption at rest | ✓ chosen at format | ✓ fscrypt | — | — | ✓ |
| Checksummed metadata | ✓ mirrored, keyed when encrypted | ✓ | ✓ | ✓ | ✓ |
| Data checksums | ✓ | — | ✓ | — | ✓ |
| Metadata self-heal (redundant copies) | ✓ | — | ✓ DUP | — | ✓ |
| Data self-heal (redundancy) | ▢ | — | ✓ RAID | — | ✓ replicas |
| Transparent compression | ✓ | — | ✓ | — | ✓ |
| Deduplication | ✓ inline | — | ✓ offline | ✓ offline | — |
| Reflink / COW file clones | ✓ | — | ✓ | ✓ | ✓ |
| Snapshots | — | — | ✓ | — | ✓ |
| Sparse files (holes) | ✓ | ✓ | ✓ | ✓ | ✓ |
| Symbolic links | ✓ target as node data | ✓ fast + slow | ✓ | ✓ | ✓ |
| Hard links | ✓ `nlink`, freed at zero | ✓ count honoured, authors none | ✓ | ✓ | ✓ |
| A file unlinked while open kept to its last close, reclaimed after a crash | ✓ pending-delete set | ✓ orphan list | ✓ | ✓ | ✓ |
| Crash consistency | ✓ COW + write barrier | ✓ journal | ✓ COW | ✓ journal | ✓ COW |
| Multi-device / RAID | — | — | ✓ | — | ✓ |
| Online scrub | ✓ verify + metadata repair | — | ✓ | ✓ | ✓ |
| Offline check / repair | ✓ + rescue | ✓ | ✓ | ✓ | ✓ |
| TRIM / discard | ✓ | ✓ | ✓ | ✓ | ✓ |
| Online grow | ✓ | ✓ | ✓ | ✓ | ✓ |
| Device-health monitoring → triggered scrub | ✓ | — | — | — | — |

TAIRiX ships drivers for ARXFS (native) and for ext2/ext3/ext4, FAT32, ADFS,
AmigaDOS (OFS and FFS), ISO 9660 (read-only but for its label: Joliet, Rock
Ridge, High Sierra) and UDF 1.02–2.60 as interoperability drivers for foreign
volumes; on removable media and in disk images each runs in user space,
reaching only its own volume's blocks. Archives mount as volumes through the
same path: zip, tar (plain, gzip'd or bzip2'd), Spark, ArcFS, Acorn DFS discs
and RISC OS Squash files read and written, RAR read, each member's RISC OS
fields carried. A copy onto ARXFS
keeps a file's RISC OS filetype, Mac type and creator, Amiga comment and
holes.

## Security & attack-vector prevention

The attack classes TAIRiX forecloses, and where each defence stands per
target. The structural defences (capability authority, process isolation,
no ambient root, signed code) are designed in from the kernel up.

| Defence (`AGENTS.md` §) | Attack vector closed | x86_64 | aarch64 | riscv64 | wasm32 |
| --- | --- | :-: | :-: | :-: | :-: |
| Capability authority, no ambient root (§4, §5.2) | Privilege escalation, confused-deputy, setuid abuse | ✓ | ✓ | ✓ | ✓ |
| Hardware process isolation (§4) | Cross-process memory disclosure / tampering | ✓ MMU | ✓ MMU | ✓ MMU | ✓ host |
| Session containment (§4, §5.4) | A program left running, unreachable, after whatever started it has died | ✓ | ✓ | ✓ | — |
| Per-call capability + input checks, fail-closed (§5.4) | Unauthorised syscall/IPC/driver access | ✓ | ✓ | ✓ | ✓ |
| Kernel per-CPU identity re-established at every trap entry (§4, §5.4) | A user-writable register steering the kernel onto another CPU's per-CPU state | ✓ GS base | ✓ `TPIDR_EL1` | ✓ `tp` anchor | — |
| Per-task floating-point register state (§4) | One task reading the float registers another task left behind | ✓ SSE per entry, rest at park | ✓ eager | ✓ lazy `FS` | ✓ host |
| No kernel register state at first user entry (§4) | A new process reading kernel pointers or another task's vector residue | ✓ | ✓ | ✓ | ✓ host |
| W^X + position-independent executables (§19.2) | Code injection, writable-executable memory | ✓ | ✓ | ✓ | ✓ |
| Kernel mappings W^X, nothing physical mapped as itself: image mapped per section, direct map non-executable, supervisor writes held to read-only (§19.2) | A NULL or stray kernel pointer landing in live memory; kernel text or read-only data overwritten, or kernel data executed | ✓ | ✓ | ▢ | — |
| Kernel cannot execute a user page (§19.2) | Kernel control flow redirected into user-supplied code (ret2usr) | ✓ SMEP if offered · ▢ without | ✓ `PXN` | ✓ ISA | — |
| Kernel cannot touch a user page but through its validated copy (§19.2) | A kernel bug or confused deputy reading or writing user memory in place | ✓ SMAP if offered · ▢ without | ✓ PAN if offered · ▢ without | ✓ `SUM` clear | — |
| User code cannot read the descriptor-table registers (§19.2) | Kernel addresses disclosed to user code | ✓ UMIP if offered | — | — | — |
| User code reaches no hardware clock or counter (§19.1) | A clock finer than the coarsened one for timing attacks; a task stopping the kernel's preemption timer | ✓ `CR4.TSD`, `CR4.PCE` | ✓ `CNTKCTL_EL1`, `PMUSERENR_EL0`, `AMUSERENR_EL0` | ✓ `scounteren` | ✓ host |
| User code drops no cached line unwritten (§4) | What memory held before it was cleared read back from beneath the cache | ✓ `INVD` ring 0 | ✓ `DC IVAC` EL1 | ✓ `senvcfg` | ✓ host |
| Load-time CFI tag vs syscall-hash (§19.2) | Control-flow hijacking across ABI/IPC | ✓ | ✓ | ✓ | ✓ |
| Software memory tagging (§19.10) | Use-after-free (software floor) | ✓ | ✓ | ✓ | ✓ |
| Zero-on-free of secrets (§4) | Secret recovery from reused memory | ✓ | ✓ | ✓ | ✓ |
| Re-authenticated screen lock (§5.4, §10) | Unattended-session takeover at the keyboard | ✓ | ✓ | ✓ | ✓ |
| Login screen split from the session authority (§4, §5.2) | Compromised login surface reading credentials or starting a session | ✓ | ✓ | ✓ | ✓ |
| Screen given to one session at a time by the session authority (§5.2, §5.4) | A program of a session left in the background taking a free screen and showing the next person a login of its own | ✓ | ✓ | ✓ | ✓ |
| Terminal purged at every session boundary (§5.4) | Next user reading the last session's screen, hidden alternate screen, scrollback, or type-ahead | ✓ | ✓ grids | ✓ | ✓ |
| Window identity from the attested launch record (§4, §5.4) | An application dressing its window as another in the title bar or taskbar | ✓ | ✓ | ✓ | ✓ |
| Per-app data store gated on attested app identity (§5.2, §16.3) | One app of a user reading or rewriting another app's settings — not expressible with per-inode uid/mode/ACL | ✓ | ✓ | ✓ | ✓ |
| Cross-app config sharing confined to a published scope (§16.3) | An app reaching another app's *private* settings through the sharing channel, or using it to probe which applications an account has run | ✓ | ✓ | ✓ | ✓ |
| Per-app sealed secret store, keyed per (account, app) (§16.3) | An app reading another app's saved passwords or tokens; a damaged or forged vault being read as "no secrets saved" | ✓ | ✓ | ✓ | ✓ |
| Per-app blob store handed over as a bounded delegation (§16.3, §24.4) | An app reading or overwriting another app's bulk data; one app filling the volume through a store no per-user quota can see | ✓ | ✓ | ✓ | ✓ |
| Per-app scratch the service names, that nothing can open (§16.3) | An app reading another app's temporary files — or its own from an earlier run — through a name it could ask for | ✓ | ✓ | ✓ | ✓ |
| Descriptor delegation attenuates by mode *and* byte extent, never widens (§5.2) | A delegated descriptor conveying more access than its grantor opened, or growing a file without limit | ✓ | ✓ | ✓ | ✓ |
| Open files bound to the node they opened, never re-resolved by path (§5.4) | A rename, a planted link or a volume attached in another's place redirecting an open descriptor onto a different file | ✓ | ✓ | ✓ | ✓ |
| Sticky shared directories (§5.3) | Another user removing, renaming or replacing your entries in a shared drop folder | ✓ | ✓ | ✓ | ✓ |
| Tree tools walk by descriptor, removals and moves held to what they read (§5.4) | A directory swapped for a link mid-walk steering `rm -r`, `chmod -R`, `chown -R`, `cp -r`, `mv`, `fstree` or the file manager's paste and delete onto another tree | ✓ | ✓ | ✓ | ✓ |
| A new node is born with its creator's mode less its umask; staged copies are owner-only (§5.3) | A private file's copy, or a tree being moved, readable by others while it is built | ✓ | ✓ | ✓ | ✓ |
| Machine settings written by one service behind `CAP_SETTINGS_WRITE`, which only an elevated administrator holds (§5.2, §16.2) | Any program of a session — or a compromised one — rewriting the login policy, the clock's sources or the interfaces' addresses; the network addressing read by an account it does not concern | ✓ | ✓ | ✓ | — |
| Capability gate guards an inode's name, not only its content (§5.3) | Unlinking or renaming a gated directory aside and planting an ungated replacement | ✓ | ✓ | ✓ | ✓ |
| Speculation hardening at every user entry and return: registers scrubbed, buffers cleared, straight-line speculation trapped (§19.1) | A speculative kernel gadget fed user-chosen registers; MDS / MMIO-stale-data sampling of kernel data; speculation past the return | ✓ | ✓ | ✓ in-order | ✓ host |
| Branch-free clamp of user-chosen table indices (§19.1) | Spectre-v1 bounds-check bypass into kernel memory | ◐ syscall number | ◐ syscall number | ◐ syscall number | ◐ syscall number |
| Stack + slab guard pages, hardware fault (§4) | Stack/heap overrun into adjacent memory | ✓ | ✓ | ✓ | — |
| Boot-stack poison guard, read back by the post-mortem (§4, §19.2) | Early-boot stack overrun corrupting `.bss` silently, before the MMU exists to fault on it | ✓ | ✓ | ✓ | — |
| Boot stack's guard read-only once the kernel root is loaded, the overrun named from the faulting address (§4) | A boot-stack overrun rewriting the page tables beneath it | ✓ | ✓ | ▢ | — |
| Root encrypted at its owner's choice, swap always encrypted (§4, §11) | Secret/data recovery at rest; on a plaintext root the files, password hashes, sealed app secrets and the signing and log-attestation keys under `/System/Security/Keys` are protected only by the disk staying in its owner's hands, so whoever reads it offline can forge sealed audit segments | ✓ | ✓ | ✓ | — |
| Capability-gated, bounded DMA carves and MMIO grants (§4, §18.1) | A driver reaching device registers or memory it was not granted | ✓ | ✓ | ✓ | — |
| DMA translation: a device reaches only its node's domain, revoked at its driver's end (§4, `plans/IOMMU.md`) | Malicious-device or compromised-driver DMA into any memory, before or after the unit takes over; a dead driver's device writing freed memory | ◐ VT-d, AMD-Vi, virtio-iommu | ✓ SMMUv3, virtio-iommu | ✓ RISC-V IOMMU, virtio-iommu | — |
| A GPU served to programs only from a node the platform's DMA translation unit translates, or on a platform declaring none; the kernel refuses its channel otherwise, audited (`plans/GPU.md` GP11.3) | A program's GPU work driving a device no unit confines, on a machine whose unit could confine it | ✓ | ✓ | ✓ | — |
| A program's own memory lent to a driver's device only by the program's grant and through a DMA translation unit, and freed only once the device has lost it (`plans/IOMMU.md` IOM19) | A device reaching memory nobody lent it; a device writing memory its owner has freed | ✓ | ✓ | ✓ | — |
| A malformed description of the DMA translation units fails closed: nothing it would have described masters DMA; on x86_64 `iommu.malformed=unconfined` publishes it untranslated instead, audited and listed by `sysinfo dma` (`plans/IOMMU.md` IOM1, IOM14) | A firmware table bug leaving every device's DMA unconfined on a machine that has a unit | ✓ DMAR, IVRS, VIOT | ✓ device tree | ✓ device tree | — |
| Isolation groups: one owner at a time for devices the fabric cannot keep apart — requester-id aliases, ACS (`plans/IOMMU.md` IOM8) | Two drivers whose devices share a bridge's alias or reach each other peer-to-peer below the unit, each reaching the other's memory or device | ✓ VT-d, AMD-Vi, virtio-iommu | ✓ SMMUv3, virtio-iommu | ✓ RISC-V IOMMU, virtio-iommu | — |
| Address translation services refused: ATS, PRI and PASID off at the device and translated requests refused at the unit; untrusted external-facing ports (`plans/IOMMU.md` IOM10) | A device presenting a pre-translated address past the unit; a hot-plugged device passing as another or reaching firmware's windows | ✓ VT-d, AMD-Vi | ✓ SMMUv3 | ✓ RISC-V IOMMU | — |
| Interrupt remapping, whole-machine or none, x2APIC under extended mode; MSI translation through a GICv3 ITS or into a RISC-V IOMMU's per-device interrupt files (`plans/IOMMU.md` IOM11, IOM12, IOM18) | A device forging an MSI — any vector, any CPU, as any requester | ◐ VT-d, AMD-Vi | ✓ GICv3 ITS | ✓ RISC-V IOMMU | — |
| A removed device's authority revoked at removal (§4, §18.4) | A vanished device's driver, or anything it delegated to, reaching its successor's registers, interrupts, endpoints or buffers | ✓ | ✓ | ✓ | — |
| Continuous fuzzing of parsers/ABI/IPC/syscalls (§19.6) | Input-handling memory-safety bugs | ✓ | ✓ | ✓ | ✓ |
| Keyed hashing of caller-chosen keys, per-boot / per-process (§26.2, §26.4) | Hash-flooding: chosen keys collapsing a hash index onto one bucket to starve a shared lock or a bonded link | ✓ | ✓ | ✓ boot seed | ◐ unkeyed |
| Unpredictable network identifiers, fail-closed without entropy (§22, §5.4) | Off-path TCP injection and SYN-cookie forgery; DNS, NTP, and DHCP spoofing through guessable sequence numbers, ports, ids, and nonces | ✓ | ✓ | ✓ | — |
| Loopback addresses and the host's own refused as a source off the wire (§26.4) | A forged packet passing as local traffic or reaching a connection between two of the host's programs | ✓ | ✓ | ✓ | — |
| Wi-Fi handshakes held to the beacon, no key installed twice, weak security refused (§5.4) | A rogue access point downgrading a network's security; key reinstallation (KRACK); joining by WEP, TKIP or WPA1 | ✓ | ✓ | ✓ | — |
| Wi-Fi controlled port: no data frame before the handshake, handshake frames kept from the stack (§5.4) | Traffic exchanged with a network that has not authenticated | ✓ | ✓ | ✓ | — |
| A private Wi-Fi address per network, nothing carried from one network to the next (§5.4) | The machine followed across networks by its address, IP identification or TCP timestamps | ✓ | ✓ | ✓ | — |
| Nearby networks and the machine's Wi-Fi readable and changeable only by an administrator or whoever is at the machine (§5.2, §5.4) | A remote shell or service locating the machine by the networks around it, or steering its radio | ✓ | ✓ | ✓ | — |
| Device firmware pinned by size and SHA-256 at fetch and at load, served to its own driver alone (§19.3) | A replaced or tampered firmware image loaded into a device | ✓ | ✓ | ✓ | — |
| A kernel-held interrupt line silenced at a sharing device past its budget (§4, §5.4) | A user-space driver starving, or forcing into quarantine, the root disk's interrupt it shares | — | ✓ | — | — |
| Hash-chained tamper-evident audit log (§19.4) | Log tampering, forensic evasion | ◐ | ◐ | ◐ | ◐ |
| Signed driver / app manifests (§9, §16.5) | Unsigned / malicious code execution | ◐ | ◐ | ◐ | ◐ |
| Supply-chain pinning: SBOM, source-hash, advisory SLA (§19.3) | Dependency compromise (xz-utils class) | ◐ | ◐ | ◐ | ◐ |
| Stack canaries / shadow stack (§19.2) | Return-address / saved-state overwrite | ◐ | ◐ | ◐ | ◐ |
| KPTI / kernel-user address-space isolation (§19.1) | Meltdown-class kernel-memory disclosure | ◐ | ◐ | ◐ | — |
| Minimum-capability parser sandboxes (§19.5) | Untrusted-input parser compromise (font/image/net/removable filesystems) | ◐ | ◐ | ◐ | ▢ |
| SMB server split: a front that parses nothing, a capability-empty protocol worker per connection, file work as the signed-in account with no capability, a folder delegated per share (`plans/SHARING.md` §1) | A hostile client compromising the SMB parser, reaching another account's files or anything outside the shared folders | ✓ | ✓ | ✓ | — |
| Untrusted shader admission: compiled in the sandbox, validated, every dynamic index guarded (§5.4, §19.5) | A hostile shader reading another context's memory or past a resource it was bound, or a malformed module reaching a driver's compiler | ✓ | ✓ | ✓ | ▢ |
| Hardware memory tagging — MTE / ADI (§19.10) | Use-after-free (hardware-enforced) | — | ▢ | ▢ | — |


## Building

Every build signs the kernel's drivers and the system's programs with a secret
key set, and the kernel trusts only what that set signed. Create one once per
machine; it is kept outside the tree, readable by you alone
([`tools/signkeys`](./tools/signkeys/README.md)):

```sh
cargo xtask keys init   # ~/.local/share/tairix/signing-keys, or $TAIRIX_SIGNING_KEYS
```

```sh
cargo xtask ci          # Full pipeline a PR must pass
cargo xtask test        # Host-side unit and integration tests
cargo xtask docs-check  # rustdoc + mdBook (with link checking)
cargo xtask run --target aarch64-rpi --profile debug
                        # Build the image and boot it in a QEMU window
                        # (display, keyboard/mouse, and a NIC on QEMU's
                        # user-mode network; also --profile installer,
                        # --cpus N, and --ram SIZE such as 512M or 2G)
cargo xtask --help      # All subcommands
```

The pinned nightly toolchain in [`rust-toolchain.toml`](./rust-toolchain.toml)
is installed automatically when `rustup` is present. External tools used by
`cargo xtask ci` are:

```sh
cargo install --locked cargo-deny mdbook
npm ci --prefix tests/integration   # with Node.js: the wasm32 harnesses' pinned browser
```

Its test stage also checks device discovery against the pinned Raspberry Pi
firmware, fetching what `target/pi-firmware` lacks; offline, set
`TAIRIX_PI_FIRMWARE` to a directory staged per `tools/mkimage/firmware.lock`.
The Pi image also carries the Wi-Fi radio's firmware, fetched once into
`target/driver-firmware` from the source its driver pins and planted only
if it matches the pin's size and SHA-256; an air-gapped build stages each
file there under its SHA-256 in hexadecimal.

The C-ABI conformance tests (`cargo xtask test --qemu`) additionally need the
pinned `clang` / `ld.lld` (`tairix_cc::REQUIRED_CLANG_VERSION`). Install them
once and the build finds them automatically — no environment variables — from
Homebrew (`brew install llvm lld`) or apt.llvm.org (`apt install clang-22
lld-22`); see [`tools/cc/README.md`](./tools/cc/README.md) for the search order.

The QEMU tests need QEMU 9.1 or newer on `PATH`; Ubuntu 24.04 and Debian 12
package older versions. `cargo xtask run` also needs a window backend (GTK, or
Cocoa on macOS) and user-mode networking (slirp). On macOS, Homebrew's `qemu`
has all three. On Linux, `tools/ci/install-qemu.sh` builds the pinned version
from signature-verified source and names any missing build prerequisite; set
`TAIRIX_CACHE_DIR` to build it somewhere other than the CI cache directory.

## Licence

Licensed under the [GNU General Public License v2.0 or later](./LICENSE)
(GPL-2.0-or-later), with an additional syscall / ABI exception
(`TAIRiX-syscall-note`) that keeps user-space programs which merely use the
kernel's system calls or its published syscall / ABI interface definitions
from being treated as derived works. See [`LICENSE`](./LICENSE) for the full
text.

TAIRiX is an independent, open-source hobby project. It is not affiliated with, endorsed by, or supported by the Rust Project or the Rust Foundation.
