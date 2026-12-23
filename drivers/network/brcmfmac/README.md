# tairix-drv-network-brcmfmac

The Broadcom/Cypress CYW43455 and CYW43456 full-MAC Wi-Fi radios over
`sdio-v1` (`plans/WIRELESS.md` W19): the Raspberry Pi 4 family's on-board
Wi-Fi. It loads the radio's firmware, speaks the firmware's protocol, and
serves `netchan-v1` to the network stack and `wlanchan-v1` to the wireless
service.

Stability tier: **experimental**.

## Hardware

- **Binds** the SDIO card the host publishes with Broadcom's codes:
  `sdio:02d0:a9a6`, which the Pi 4's radio states, `sdio:02d0:a9bf` and
  `sdio:02d0:4345`. The first is the CYW43430's too, so the code only finds the
  card; the chip's own identity says which part it is, and any but a 4345 is
  declined.
- **The chip**: id `0x4345`. Revision 9 is the CYW43456 (Pi 400 and some
  Compute Module 4 boards), revisions 6–8 and from 10 the CYW43455 (Pi 4
  Model B, Compute Module 4); earlier revisions are refused. Its cores are
  found through the AXI enumeration ROM, walked within the ROM's span.
- **The firmware** sits in the bundle's `Firmware/` beside `Run`, each file
  pinned by size and SHA-256 in `src/firmware.rs` (RPi-Distro
  `firmware-nonfree` at a fixed commit) with its licence. The driver reads
  it through the kernel's firmware endpoint and refuses any file that is not
  the pinned one.

## Bring-up

The backplane clock, the chip recognised, its processor halted and then its
RAM sized — held in reset, as power-up leaves it, neither answers — the image
and the board's NVRAM written to RAM a word at a time and read back, the
processor started at its reset vector, the HT clock held, function 2 and the
card's interrupts on. A bring-up that fails records the step, why, and the
command or variable the firmware was last asked.
Then the firmware's settings: the regulatory blob, the events the driver
takes (through the extended mask, which reaches the external-authentication
events), the scan dwell times, minimum power consumption while idle, its
address, neighbour and checksum offloads off (the stack answers for itself),
its capabilities (`cap`, read token by token), firmware roaming off (the host
roams), and the regulatory channel list. What the radio does without, the
firmware may refuse: each refusal is recorded by name and code, and a channel
it says nothing of is only listened on.

## The radio

- **Scans** by escan, active (a wildcard probe and one per hidden name) or
  passive; each result is checked against its own lengths before any of it
  is believed, and lands in the channel's bounded table.
- **Joins** open, WPA2-Personal (PSK, PSK-SHA256) and WPA3-Personal, CCMP
  with management-frame protection where the firmware has it. The host runs
  every 4-way handshake over EAPOL. SAE is the host's too, relayed through
  the firmware's external authentication (`mgmt_frame`, event 188,
  `auth_status`) where its capabilities name `sae_ext` — the pinned CYW43455
  firmware's; the pinned CYW43456 firmware runs no SAE, so that radio offers
  WPA2 alone. An association is reported with the elements the firmware says
  its request carried, which the host's handshake repeats.
- **EAPOL** frames go to the wireless service whatever the port; data
  reaches the stack only once the service opens the controlled port, and
  stops when the join ends.
- **Keys** are installed after every EAPOL frame sent before them has gone,
  and erased from the driver and the shared region once sent.
- **Addresses**: a join or an unassociated scan goes from the address it is
  given.

## The bus

SDPCM frames over function 2: credit from every header the processor sends,
two frames' credit kept for commands so data never holds one back, the
processor's flow control followed, read-ahead and superframes read whole, and
a malformed frame terminated and refused. Every command is waited for on the
card's interrupt within a bound. The bus stays clocked while the radio runs.

## Limitations

Station mode only: no access point, P2P or monitor mode. No firmware SAE or
firmware 4-way (no pinned firmware offers the former, and the host keeps the
latter). Received data beyond the frames held for the stack is dropped, as a
NIC drops into a full ring, so events behind it still arrive.

## Capabilities

`CAP_IPC_ENDPOINT`, `CAP_SHM`, `CAP_IPC_BIND_PRIVILEGED`, `CAP_HW_EMIT`,
`CAP_LOG_EMIT`.

## Load and unload

Loadable at runtime. A new instance halts the processor and loads the
firmware afresh; the card's host releases the card when an instance ends.

## Tests

A model of the dongle at its SDIO registers — `ChipCommon`, the enumeration
ROM, the cores' wrappers, the processor's RAM, function 2's frames and a
scripted firmware: the chip, the backplane, the bus, the protocol, the
bring-up and its failures, and the radio through the real `wlanchan-v1`
server — scans, WPA2 and host-SAE joins, the handshake and the port, keys,
departures, the signal, thresholds, the country, and a halted firmware.
There is no QEMU vertical: QEMU models no SDIO radio. The live path is an
on-metal acceptance item in `plans/PI.md`.
