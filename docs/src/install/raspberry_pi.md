# Installing TAIRiX on a Raspberry Pi 4

`cargo xtask image --target aarch64-rpi` (equivalently `cargo xtask build
--target aarch64-rpi`, with or without `--headless`) emits
`images/tairix-aarch64-rpi-<profile>.img`, a flashable SD-card image for
the Raspberry Pi 4 (BCM2711). The builder is `tools/mkimage`
(`tairix-mkimage`): pure Rust, no `parted`/`mkfs` shell-outs (`AGENTS.md`
§12), with every partition laid down by the real in-tree filesystem
drivers.

The `cargo xtask ci` image gate assembles both profiles end to end on every
change and boots each one's card on QEMU's model of the board, so a change
that breaks an image cannot land green.

Two image profiles exist (`--profile`, default `debug`):

- **`debug`** — the development image: the root volume is seeded with a
  `/System/Security/Users` database carrying the single test account
  `root` / `root` (salted and hashed per build, `lib/users`) **and** the
  matching `/System/Security/Groups` registry (the `wheel` group, gid 0,
  the account's primary group), so the login prompt is usable — and the
  kernel's identity table builds — without running the installer. A debug
  image must never ship.
- **`installer`** — the shippable image: no user accounts; the first-boot
  installer (`AGENTS.md` §11) authors the user database and group registry.

## Image layout

| Region | Contents |
| --- | --- |
| Sector 0 | MBR: three primary partitions, `0x55AA` signature |
| Partition 1 (`0x0C`, FAT32, 64 MiB at sector 2048) | `start4.elf`, `fixup4.dat`, `bcm2711-rpi-4-b.dtb`, `overlays/disable-bt.dtbo`, generated `config.txt`, `kernel8.img`, and `root.unlock` for an encrypted root only |
| Partition 2 (`0x7E`, ARXFS, sized to its content, directly after partition 1) | read-only, signed-bundle `/System` volume (the §16.2 skeleton), plaintext — integrity rests on the per-bundle signatures, `AGENTS.md` §18.6 — and mounted read-only before the root (the design-B pre-unlock driver store, `plans/PI.md`) |
| Partition 3 (`0x7F`, ARXFS, 64 MiB as built, directly after partition 2, grown to the end of the card at the first boot) | data-root volume with the `AGENTS.md` §16 skeleton (`/Users`, `/System/Logs`, `/System/Settings`, `/System/Security`), plus — for a debug image — the seeded `Users` database and `Groups` registry; plaintext, or encrypted under a passphrase-derived key with `--encrypt-root` |

The read-only `/System` volume carries, beside its signed driver and app
bundles, the **discovered system payload**: each command app's
internationalised `Help/` tree, its bundle `Resources/`, and the desktop's
graphics assets — icon masters, wallpapers and cursor sets — planted under
`/System/Graphics` (`AGENTS.md` §16.2, §10). All of it is discovered from its
own on-disk sources at build time (`tools/syshelp`) and planted by one shared
walk, so a new help document, resource or graphics asset ships without
editing the image builder. The walk plants the drivers first and the services
next, each settled on the medium before the next: a boot reads those before
anything else, and what is read together then lies together. Each asset is validated against its own family's
contract as it is discovered, so an unresolvable name or an over-large file
fails the image build closed rather than shipping artwork that would silently
render as a fallback glyph or never be offered.

The `/System` partition is a whole number of 32 MiB grains: the planted bytes
rounded up, plus one grain whenever the filesystem's own metadata does not fit
beside them (`tairix_syshelp::build_system_volume`). The image grows with what
it ships instead of failing against a fixed partition size, and is never more
than one grain larger than it needs to be. The kernel finds every partition by
its MBR type, never by offset.

`root.unlock`, present only beside an encrypted root, is its plaintext
key-derivation descriptor (`AGENTS.md` §11): the per-volume random salt and
PBKDF2 iteration count the bootstrap reads — before anything is decrypted — to
turn the operator passphrase into the volume key. It is the analogue of a LUKS
header and carries no secret. The passphrase is never stored on the image. The
boot refuses a disk whose boot partition disagrees with its root: a descriptor
beside a plaintext root, or an encrypted root with none.

`kernel8.img` is the freestanding aarch64 `tairix-kernel` ELF (release
profile, loaded at `0x20_0000` by `aarch64-rpi4.ld`) flattened to the raw
binary the GPU bootloader copies to memory — see the boot-protocol facts
of record in [aarch64](../platform/aarch64.md). The generated
`config.txt` sets `arm_64bit=1`, `kernel=kernel8.img`, `enable_uart=1`,
`dtoverlay=disable-bt` (the PL011 `UART0` on the GPIO 14/15 header — the
overlay itself is a pinned firmware input staged on the partition at
`overlays/disable-bt.dtbo`), `disable_overscan=1` (the firmware's default
per-edge overscan margins shrink both the display size it reports and the
surface it allocates, so leaving them on frames the console and the desktop
in a black border), `init_uart_clock=48000000` (the PL011
reference clock the kernel's baud divisors assume), and
`init_uart_baud=115200`. The image builder imports
`tairix_arch_aarch64::uart_init::CONSOLE_BAUD` when it writes that firmware
setting, so both image profiles and the kernel share one line-rate
definition. The kernel programs the serial console to that same 115200 8N1
setting at boot (`tairix_arch_aarch64::uart_init`: GPIO 14/15 pin mux plus
PL011 line registers; plus `armstub=armstub8.bin` only when that optional
stub is staged). The serial log is **best-effort**: logging never blocks the
kernel on the UART, so a burst that outruns the line drops log bytes rather
than stalling drivers (the debug build also uses a larger in-RAM serial ring
to make that rare).

## The firmware blobs

The Pi boot firmware is third-party redistributable binary (Broadcom /
Raspberry Pi Ltd) and is **not** committed to this repository. It is a
pinned, checksummed build input (`AGENTS.md` §19.3): the manifest
`tools/mkimage/firmware.lock` pins the upstream HTTPS `source` directory
and the exact byte length and SHA-256 of each required file at the
pinned release, and the build refuses — fail closed — any missing,
resized, or altered blob.

No staging step is needed: `cargo xtask image` fetches any blob missing
from its cache (`target/pi-firmware/`) from the pinned source via
`curl` (HTTPS only) and verifies every byte against the manifest before
use — a download that fails the checksum gate is deleted and the build
stops. Verified blobs are fetched once and reused across builds.

For air-gapped or pre-staged builds, place the manifest's files in a
directory yourself and pass `--firmware <dir>` or set
`TAIRIX_PI_FIRMWARE=<dir>`; an operator-staged directory is only ever
verified, never written. (The standalone `tairix-mkimage rpi` CLI always
takes `--firmware`: `tools/mkimage` itself performs no network I/O,
`AGENTS.md` §12.)

The optional `armstub8.bin` (the PSCI secondary-core stub) has no
official binary release; first boot does not need it because the kernel's
boot stub parks the secondary cores itself. When SMP-on-metal pins a
stub build, its hash joins `firmware.lock` and the generated `config.txt`
gains the `armstub=` knob automatically.

## Building the image

```sh
cargo xtask image --target aarch64-rpi
```

This one step builds the aarch64 kernel, fetches any missing firmware
blob from the pinned source, verifies the firmware against the
manifest, and writes `images/tairix-aarch64-rpi-debug.img`, the flashable
image, for the default `debug` profile; pass `--profile installer` for the
installer image. The image is replaced whole, written beside the old one and
renamed over it: a build cut short leaves the previous image, and a
`cargo xtask run` session still running keeps the disk it booted. Add `--boot`
to boot the finished card on QEMU's model of the board, as the gate does with
both profiles
([a card booted on the board's own model](../platform/aarch64.md#a-card-booted-on-the-boards-own-model));
an encrypted root's waits for its passphrase, so it cannot be.

The root partition is **plaintext** in both profiles, so the image boots with
no passphrase. A debug image can be asked for with an encrypted root instead,
`--encrypt-root`: the build provisions a per-volume `root.unlock` descriptor
(random salt + PBKDF2 cost), runs the debug passphrase `root` through it to a
256-bit key, and formats the root under that key. The boot then draws the
`ARXFS passphrase:` prompt; type `root` to unlock. A wrong entry is refused
after a short delay and re-prompted indefinitely (the root cannot mount without
the right passphrase), so mistype freely. That build also writes
`images/tairix-aarch64-rpi-debug.rootkey`, the derived key (64 hex digits,
owner-readable only), for mounting the volume on a host; it can equally be
re-derived from the on-image descriptor and the passphrase. An installer image
is never encrypted: whether to encrypt a real installation is the first-boot
installer's question to its user (`AGENTS.md` §11, PLAN.md Stage 8), which
formats the root under the passphrase the user chooses.

## Flashing and first boot

Write the image to an SD card (replace `sdX` with the card device — this
destroys its contents):

```sh
sudo dd if=images/tairix-aarch64-rpi-debug.img of=/dev/sdX bs=4M conv=fsync
```

Connect a 3.3 V serial adapter to the Pi's UART header (GPIO 14/15,
**115200 8N1** for both image profiles),
insert the card, and power on. The firmware loads
`kernel8.img` at `0x8_0000` and enters it at EL2 with the DTB pointer in
`x0`; the kernel discovers the PL011 console, GIC, timer, and memory map
from that device tree — the same code path the QEMU `virt` board boots —
and brings up user mode (PID 1 `init` spawning the shell over the
standard streams).

The on-metal bring-up checklist and its UART-log acceptance artefacts
are tracked per stage in `plans/PI.md` (P7–P10); QEMU has no usable Pi-4
model, so real hardware is the acceptance environment for the
peripherals (`plans/PI.md` §0.4).
