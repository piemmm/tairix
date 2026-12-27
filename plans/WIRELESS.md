# WIRELESS.md — Wi-Fi: the 802.11 engine, the wireless service, its drivers, its surfaces

Binding under `AGENTS.md`. The staged plan for first-class Wi-Fi: the pure
802.11 protocol engine and its RSNA/SAE cryptography, the wireless device
channel every Wi-Fi driver serves, the `wland` service that owns station
management and the known-network store, the `wifi` command, the desktop's
network signal and Wi-Fi panel, the Settings *Wi-Fi* pane, the stack's handling
of a link that moves between networks, and the Raspberry Pi 4's CYW43455 radio
behind its SDIO host. Read first: `AGENTS.md` (§2, §4, §5, §8, §16, §17, §18,
§19, §24, §26, §28), `plans/NETWORK.md` (the stack and the `netchan-v1` seam
this extends), `plans/DHCP.md`, `plans/NEW-DESKTOP-SETTINGS.md` (§0, §2, §3),
`plans/NEW-TASKBAR.md` T8, `plans/NOTICE.md`, `plans/SUPPLIERS.md`,
`plans/PI.md`, `plans/CAPABILITY_USE.md`. `abi-v1` is not frozen: every ABI
change here is an ordinary in-place evolution, with the C header regenerated.

## Ledger

| id | What it is | Status |
|---|---|---|
| W1 | `lib/crypto` 802.11 constructions — PRF-SHA1, the 802.11 KDF over SHA-256/384, HKDF-SHA256, AES key wrap, the passphrase PSK — and SAE's group-19 arithmetic (constant-time hunting-and-pecking, hash-to-element, commit, confirm), proven by IEEE 802.11 Annex J vectors | done |
| W2 | `lib/wlan` foundation: channels and bands, the information-element walk and typed elements, the RSNE/RSNXE codec and negotiation, status and reason codes, the BSS description and its security class, scan results folded into networks; fuzzed | done |
| W3 | `lib/wlan` RSNA: the EAPOL codec, the key hierarchy, the supplicant's 4-way and group handshakes with the key-reinstallation defences and management-frame protection; the AP-side authenticator in `tests/wlanap`; fuzzed | done |
| W4 | `lib/wlan` SAE: the commit/confirm protocol over hunting-and-pecking and hash-to-element, anti-clogging tokens, group rejection, retransmission and the PMKSA cache; the responder in `tests/wlanap`; fuzzed | done |
| W5 | `lib/wlan` station management engine: scan scheduling, network selection, the join sequence for every security path, supervision, reconnection, host roaming, hidden networks, failure classification — pure and deterministic | done |
| W6 | The ABI: `wlanchan-v1` (driver control channel), `wlan-v1` (client protocol and the device hand-off frame), the wireless link medium and the attachment in `DeviceFacts`/`ServiceReport`, `NetIfKind::Wireless`, `NoticeTopic::Wireless`, `WLAN_ENDPOINT`, the `wland` account, its event range, `NET_WIRELESS_STATE` and its broker, the `state:net/<iface>/wireless/…` readings, the `wifi` pane name, the display lease observable by `wland`; C header, fuzz arms | done |
| W7 | The stack follows a moving link: no address work while the link is down; a new attachment re-validates (DHCPv4 INIT-REBOOT, DHCPv6 Confirm, router solicitation, unsolicited reports, announcement) or starts fresh on a different network; nothing carried between networks that links them (IP identification, TCP timestamps); the device's current and permanent addresses; the interface kind from the device; one interface-name grammar; re-binding after a driver or stack restart | done |
| W8 | `lib/netchan` as a composable channel; `lib/wlanchan`, the driver side of `wlanchan-v1` and a radio's whole serve loop; `devmgr` reads a device's channels once its driver settles, names a radio `wlanN`, hands its frames to the stack and its control to `wland` under the stack's name for it; `IfaceKind::Wireless` | done |
| W9 | `wland`: the device table, the engine glue, the known-network store, private addresses, the seat and administrator authority, the machine policy, notices, audit, the System Information broker surface; a boot service | done |
| W10 | `lib/wlanclient` and the `wifi` command: status, scan, list, connect, disconnect, known, forget, autojoin, radio; the passphrase asked with echo off; thirteen-locale help | done |
| W11 | The simulated radio: a test-only driver over virtio-net with FullMAC semantics and in-driver access points; the QEMU verticals on all three targets — scan, join WPA2 and WPA3, lease, echo, a second network | done |
| W12 | Icons: the Wi-Fi signal in four strengths, off, and joining; the secured-network mark | done |
| W13 | The desktop: the network signal shows Wi-Fi strength, its readout names the network, a primary press opens the Wi-Fi panel (radio, current network, nearby networks, *Other Network…*, *Wi-Fi Settings…*), and the session draws the join window and its refusals | done |
| W14 | The Settings *Wi-Fi* pane: radio, the connection and its details, known networks (auto-join, private address, forget), nearby networks and joining, a hidden network, and the administrator's policy rows | done |
| W15 | Kernel line arbitration: a kernel service may share a level-triggered line with user drivers whose nodes state their device's interrupt gate, which the kernel reads to hold each fire for the device raising it alone, and shuts when one is left raising the line past its budget, when a storm is charged to the devices sharing it, and on release; the SD-card floor shares its line | done |
| W16 | `lib/sdhci`: the SD Host Controller standard layer hoisted out of the EMMC2 floor driver (registers, capabilities and clock, command issue and completion, PIO and ADMA2 staging, the signal enables and their restoration after a kernel silence, the 32-bit-access rule); the floor rebased on it unchanged | done |
| W17 | The SDIO host: `drivers/bus/sdio/sdhci` binds the Pi 4's `brcm,bcm2835-sdhci`, brings up the card (CMD5/3/7, 4-bit, high speed), reads CCCR/FBR/CIS, publishes the card node with its `sdio-v1` channel; `sdio-v1` in `lib/abi`; the clock manager describes the EMMC clock; the SD1 pins set at boot | done |
| W18 | Driver firmware: a driver bundle's `Firmware/` directory, the store treating only `Run` as an image, the kernel's firmware endpoint granted only to a driver loaded from such a bundle and answering from that bundle alone, firmware pinned by size and SHA-256 in the driver crate and verified at fetch and at load, fetched and planted by the image build with its licence | done |
| W19 | `drivers/network/brcmfmac`: the CYW43455/43456 FullMAC driver over `sdio-v1` — chip recognition, firmware/NVRAM/CLM download, clocks, SDPCM, BCDC, events, the data path with the EAPOL diversion and the controlled port, station operations, host SAE relayed through the firmware's external authentication — serving `netchan-v1` and `wlanchan-v1` | done |
| W20 | The Pi 4 image and discovery: the `mmcnr` node and its card in the port's fixture and tests, the bundles planted, the on-metal acceptance item in `plans/PI.md` | done |
| W21 | Docs: the `docs/src/` pages, the README matrix, `AGENTS.md` §3/§15.18/§16.2, `PLAN.md`, and the touched plans (NETWORK, DHCP, NEW-TASKBAR, NEW-DESKTOP-SETTINGS, PI, NOTICE, USERS, CAPABILITY_USE) | done |

The ledger is the one status record; the prose states design and invariants.

## 0. Scope and decisions (binding)

- **Station mode, done completely.** TAIRiX joins networks: open, WPA2-Personal
  (PSK, PSK-SHA256), WPA3-Personal (SAE, hunting-and-pecking and
  hash-to-element) and the WPA2/WPA3 transition mode, with management-frame
  protection negotiated (required under WPA3). It never joins WEP, TKIP or WPA1
  — broken ciphers are refused, not offered behind a warning. Enterprise
  (802.1X/EAP), OWE, Fast BSS Transition and access-point mode are later plans
  that consume the same seams; none is speculated here.
- **The host owns station management; drivers are radios.** Scanning policy,
  selection, the join sequence, the 4-way and group handshakes, SAE, roaming
  and reconnection live in the pure `lib/wlan` engine driven by `wland`. A
  driver performs MLME primitives and moves frames. A FullMAC radio that
  cannot relay SAE to the host runs SAE and its 4-way itself, and the engine
  hands it the password for that one join — the only path on which a secret
  leaves `wland`. The Pi 4's pinned CYW43455 firmware relays SAE (external
  authentication), so SAE stays the host's there. The PSK 4-way is always the
  host's.
- **Two channels per radio, one per concern.** The driver serves `netchan-v1`
  to `netstack` (Ethernet frames, unchanged in shape) and `wlanchan-v1` to
  `wland` (control, events, EAPOL). The stack never sees a management frame;
  `wland` never sees a data frame. EAPOL rides the control channel, so the
  stack's receive pre-filter and socket surface are untouched, and the driver
  admits no data frame but EAPOL until `wland` opens the controlled port.
- **One known-network store, owned by `wland`.** Machine-wide, like iwd and
  macOS: a network joined is joined for the machine. `wland` is its one reader
  and writer, under `/System/Settings/Wireless` (owner-only). Passphrases are as
  safe at rest as the root volume and no safer — stated plainly, as the
  app-data vault does, never dressed in a key stored beside them. No request
  shape returns a secret.
- **Who may change the machine's network.** An administrator (`CAP_NET_ADMIN`)
  from anywhere; whoever is at the machine — the login session holding the
  seat's display, with every process inside it, or a login on an installed
  (physical or serial) console while the screen is the text console's — under
  the machine policy `wireless.control` (`seat`, the default — macOS and
  NetworkManager parity; or `admin`, which leaves them reading only, refused
  `ReadOnly`). The System Information broker reads for its callers. Everyone
  else — a remote shell, a service — reads nothing (`PermissionDenied`): nearby
  networks and BSSIDs locate the machine. No new capability: administration is
  `CAP_NET_ADMIN`, presence is the kernel-attested login session against the
  display lease, or the kernel-attested console.
- **A link that moves is a new attachment.** The device reports an attachment
  generation and, where it knows it, the identity of the network attached. The
  stack re-validates what it holds on a new attachment to the same or an
  unknown network and starts fresh on a different known one. This replaces the
  stack's present behaviour — nothing at all on link-up, and DAD and router
  solicitation sent into a dead link — for every NIC, not only Wi-Fi.
- **Private addresses by default.** Each network is joined from a stable
  address derived for that network alone (locally administered, keyed by a
  per-installation secret), so the machine cannot be followed across networks;
  each scan while disconnected goes from a fresh random address, and a radio
  that cannot set one only listens. A network may be set
  to the hardware address where the network filters by it.
- **The hardware is the Raspberry Pi 4's CYW43455**, a Broadcom FullMAC radio
  on the SoC's legacy SDHCI controller, and the CYW43456 of the Pi 400 and
  some Compute Module 4 boards (the same chip at revision 9). Their
  proprietary firmware is fetched at image build from a pinned commit, verified
  by size and SHA-256 at fetch and again by the driver at load, and shipped
  with its licence. The pinned CYW43456 firmware runs no SAE, so that radio
  joins WPA2 networks alone. Other radios serve the same two channels.
- **The surfaces hold no authority of their own.** The CLI, the session and
  Settings reach `wland` over `wlan-v1` and are admitted by who is calling; a
  machine-policy change is the elevated `configure` run every other machine
  setting takes. No surface ever waits on `wland` on its event loop.

## 1. Architecture

```
wifi (CLI) ─┐  session (taskbar, join sheet) ─┐  Settings (Wi-Fi pane) ─┐
            └──────────────── wlan-v1 over WLAN_ENDPOINT ───────────────┘
                                     │  admitted: CAP_NET_ADMIN, or the seat's login session
                                     ▼
                         userland/net/wland  (lib/wlan engine per radio, store, policy)
                                     │  wlanchan-v1 (control, events, EAPOL)
      devmgr ── BindDevice ──►       │
                                     ▼
 netstack ◄── netchan-v1 ──── drivers/network/<radio>  (FullMAC: brcmfmac; test: wlansim)
 (frames, attachment)                │  sdio-v1 (brcmfmac only)
                                     ▼
                         drivers/bus/sdio/sdhci  (lib/sdhci)
```

- `lib/wlan` — pure, `no_std` + `alloc`, `#![forbid(unsafe_code)]`, no I/O:
  codecs, the RSNA and SAE state machines, selection, the station engine. Time
  and randomness are injected; every decoder is total, bounded and fuzzed.
- `lib/crypto` — the only crate naming a cryptographic dependency; every 802.11
  construction is built there over the audited primitives.
- `lib/abi::driver::wlan_channel` (`wlanchan-v1`) and `lib/abi::wlan`
  (`wlan-v1`) — versioned, fail-closed wire contracts.
- `lib/wlanchan` — the driver side of `wlanchan-v1` every radio driver links:
  admission, the event notifier with back-pressure, the BSS table.
- `lib/wlanclient` — the one client of `wlan-v1` (CLI, session, Settings).
- `userland/net/wland` — the service.
- `drivers/network/brcmfmac`, `drivers/bus/sdio/sdhci`, `lib/sdhci` — hardware.
- `tests/integration/wlansim_program`, `tests/wlanap` — the simulated radio and
  the access-point side the tests drive the engine against.

## 2. The engine (`lib/wlan`) and its cryptography

### 2.1 Cryptography (`lib/crypto::ieee80211`, `lib/crypto::sae`)

- **802.11 constructions** over the audited HMACs: PRF-n over HMAC-SHA1
  (802.11-2020 §12.7.1.2), KDF-Hash-Length over HMAC-SHA256/384 (§12.7.1.7.2:
  16-bit little-endian counter from 1, label, context, 16-bit length in bits),
  HKDF-SHA256 extract/expand (the `hkdf` crate), AES key wrap and unwrap (RFC
  3394, the `aes-kw` crate), the passphrase PSK (PBKDF2-HMAC-SHA1, 4096 rounds,
  SSID salt, 256 bits), the EAPOL MICs (HMAC-SHA1-128, AES-128-CMAC). Every
  key-bearing output is a wiped type.
- **SAE over group 19** (P-256, `p256` with `hash2curve`):
  - hunting-and-pecking PWE: exactly 40 rounds whatever the outcome, the
    quadratic-residue test through constant-time point decompression, the
    found value selected by mask, never by branch (the Dragonblood timing
    class);
  - hash-to-element: `PT` from SSID, password and optional identifier
    (HKDF + SSWU twice + add), `PWE = val·PT` from the two addresses;
  - commit: scalar `(rand + mask) mod r`, element `−mask·PWE`; peer validation:
    `1 < scalar < r`, element on the curve and not the identity;
  - `k = F(rand·(peer_scalar·PWE + peer_element))`, keyseed, `KCK ‖ PMK` by the
    KDF, PMKID, the confirm HMAC.
  - Group 19 only: every WPA3 AP must offer it; a group the engine does not
    support is answered with the standard rejection, never guessed.
- **Vectors**: Annex J.10 (H&P commit, KCK, PMK, PMKID; H2E PT→PWE), the
  passphrase PSK vectors, RFC 3394, the 802.11 PRF/KDF vectors, RFC 5869.

### 2.2 Vocabulary and codecs

- Channels: band (2.4, 5, 6 GHz), number, centre frequency, width — numbering
  per band, frequency derived, never a table copied per caller.
- The IE walk is total and bounded (`MAX_ELEMENTS`, and the radio channel's
  2304-byte `MAX_BSS_IES`); a BSS is read from its SSID (0–32 arbitrary
  octets, never assumed UTF-8), supported rates (the hash-to-element-only
  selector), RSNE, RSNXE, HT/VHT/HE operation (the width), BSS load (the
  utilisation), and vendor elements (WPA1 recognised only to refuse it), each
  at most once.
- RSNE: version, group cipher, pairwise and AKM suite lists (bounded), RSN
  capabilities (MFPC/MFPR), PMKID list, group management cipher. Negotiation
  picks AKM (SAE ≻ PSK-SHA256 ≻ PSK), pairwise (GCMP-256 ≻ CCMP-128 where both
  ends do), MFP, and the group management cipher, or refuses.
- Security class of a BSS: `Open`, `Wpa2Personal`, `Wpa3Personal`,
  `Wpa3Transition`, `Enterprise`, `Unsupported(reason)` (WEP, TKIP, WPA1).
- A *network* is (SSID, security class); scan results fold BSSes into networks
  with the strongest signal, the bands seen and the BSS count.

### 2.3 RSNA

- EAPOL-Key codec (descriptor 2, key information bits, replay counter, nonce,
  RSC, MIC of the AKM's length, key data) and the KDEs (GTK, IGTK, PMKID, MAC).
- Supplicant 4-way (§12.7.6): message 1 → SNonce (injected CSPRNG), a
  pending PTK, message 2 repeating the RSNE and RSNXE the association request
  carried; message 3 verified under the
  pending PTK (MIC, replay counter, the same ANonce, the AP's RSNE and RSNXE
  identical to its beacon's — the downgrade check), GTK and IGTK unwrapped;
  message 4; then the PTK comes into force, the keys are installed and the
  port opened. The group handshake (§12.7.7) re-keys the GTK under the PTK in
  force, so an unauthenticated message 1 can never break a re-key. A
  Transition Disable KDE ending WPA3-Personal transition marks the network
  WPA3-only: it is never again joined with a PSK.
- **The request as sent rules.** A full-MAC radio may write an RSNE of its own
  into the association request, and an AP ends the 4-way when message 2 differs
  from what it heard. The engine asks for one RSNE, is told what the request
  carried, and repeats that: a request naming other suites, or offering no
  protection where the join requires it, ends the join; one that leaves out
  protection only offered joins without it. A difference is recorded.
- **Key-reinstallation defences**: a key already installed is never installed
  again (the replay counter only moves forward; a retransmitted message 3 is
  answered and installs nothing; a GTK/IGTK equal to the installed one is not
  reinstalled), and message 1 with a stale replay counter is ignored.
- MFP: required for SAE; IGTK installed; the device enforces BIP.

### 2.4 SAE

- States: Nothing → Committed → Confirmed → Accepted; H2E (status 126) when the
  AP's RSNXE advertises it and the radio's association request carries the
  station's RSNXE (`DeviceFeatures::JOIN_ELEMENTS`), since message 2 repeats
  what the request carried; H&P otherwise; anti-clogging token (status 76)
  echoed once per commit; an unsupported group (77) ends the attempt; bounded
  retransmissions (`dot11RSNASAESync`) and timeouts; the confirm is verified in
  constant time.
- PMKSA cache: PMK and PMKID per (BSSID, network), bounded, lifetime-aged,
  offered by PMKID with Open System authentication so a reconnection skips
  SAE; an AP that no longer holds it answers status 53 and SAE runs again.

### 2.5 The station engine

- `lib/wlan::sme::Station`, one per radio: `Off`, `Idle`, `Scanning`,
  `Joining{stage}`, `Connected`, `Disconnecting`, `Faulted`. Sans-I/O and
  deterministic: commands, device events, call replies and the clock go in
  through a `Ctx` (the time, the CSPRNG, the known set and an unsaved join's
  profile); out come encoded `wlanchan-v1` calls in wiped buffers, each with a
  `Purpose` its reply is handed back with, service events (connected, join
  failed, disconnected, WPA3-only, device fault, setting refused), the next
  deadline, and the status `wlan-v1` reports.
- Every join has an id that every request and event about it carries; an
  event about another join is ignored and a `Stale` reply is left to the event
  that explains it, so nothing late is credited to the wrong join.
- Every automatic join is chosen on a timer tick, never inside the step that
  ended the last: a run of failures cannot recurse, and the service sees each
  outcome before the next choice.
- Scanning: on radio-up, on demand (deferred until a join settles), and while
  idle with an auto-join network remembered, on a one-shot schedule backing
  off from 10 s to 5 min; never while connected except to roam. Unjoined,
  active scans probe by name for remembered hidden networks, in turn when they
  outnumber the radio's slots, and each goes from a fresh random address; a
  radio that cannot set one scans passively unless a hidden network must be
  named. Joined, a scan names the joined network alone, and only when it is
  hidden.
- Selection (`lib/wlan::select`): candidates are BSSes of auto-join profiles
  whose security negotiates with the radio and the profile's credential (a
  passphrase spelling 64 hex digits is the PSK where a BSS takes one and SAE's
  password only where none is; a WPA3-only profile takes no PSK). Secured
  beats open whatever the signals, so a spoofed open network never outbids a
  secured one; then above −80 dBm beats below; then SAE ≻ PSK; then signal
  with 10 dB for 5/6 GHz; then the lower BSSID. A
  BSS that failed is passed over 60 s, doubling to 10 min; a network whose
  credential failed three times in a row is not joined on its own again
  until it changes.
- Join paths: open; host PSK; host SAE (external authentication); a cached
  PMK by PMKID; offloaded SAE where the radio cannot relay it. Each stage has
  a deadline; SAE retransmits every 300 ms up to five times. A 4-way frame
  that reaches the engine before the word of its association is held for it.
- Supervision: a link the AP ends or loses → rescan and rejoin through
  selection; an explicit disconnect stops auto-join until a join, the radio
  turned on, or a resume.
- Roaming: below −72 dBm (thresholds armed at the roam and signal-bar edges,
  or a 10 s poll where the radio has none), a background scan backing off from
  20 s to 5 min; a BSS of the same network at least as secure and 8 dB better
  is joined, and its port opening is a roam, so the stack keeps its addresses.
- Failure classes surfaced to the user: wrong passphrase (an SAE confirm that
  fails, an SAE exchange that dies after the AP accepted the commit, a PSK
  4-way the AP ends after message 2 for any reason but the elements differing),
  network not found, refused (status or reason code), no answer, unsupported security, device fault, superseded,
  lost, and a security check failed (the AP's handshake contradicts its
  beacon).

## 3. The driver channel (`wlanchan-v1`)

- Published as a `tairix,wlanchan` child of the radio's node beside its
  `tairix,netchan`, on an endpoint from its own `DEVICE_CHANNELS` block; bound
  restricted-sender `{CAP_NET_RAW}` and admitted for `wland`'s account alone,
  then for the instance attached.
- Requests: `Info` (bands, channels, ciphers, AKMs, abilities, the permanent
  address, scan limits); `Attach{notify}`; `Detach`; `Scan{id, active, ssids,
  channels, address}` (an active scan probes every network and, by name, each
  SSID listed); `Results{offset, limit}` (the driver's bounded BSS table,
  paged); `Join{join, bssid, ssid, channel, akm, ciphers, mfp, address, ies,
  auth}` with `auth` one of open, host SAE, offloaded SAE (password);
  `AuthTx{join}`; `AuthDone{join, status, pmkid}`; `EapolTx{join}`;
  `SetKey{join, key}` (installed only after earlier EAPOL frames have left);
  `OpenPort{join, attachment}`; `Disconnect{reason}` (answered once the radio
  has left, with no event); `Radio{on}`; `Country`; `PowerSave`; `Signal`;
  `Thresholds`.
- Events to the attached port: `ScanDone`, `AuthStart{join, bssid}`,
  `AuthRx{join}`, `Associated{join, bssid, request}` (the elements the
  association request carried, empty where the radio cannot say),
  `JoinFailed{join, stage, status}`, `EapolRx{join}`, `PortAuthorized{join}` (offloaded handshakes),
  `Disassociated{join, reason, by_peer}`, `Signal`, `RadioChanged`,
  `DeviceFault`. Bounded and small; scan results are pulled, never pushed, so
  a scan cannot flood a port.
- Every key and credential frame is wiped by both sides after use: the
  driver erases each request it served.
- **The serve loop** (`tairix_wlanchan::serve_radio`): one wait set over the
  frame channel (`tairix_netchan::NetChannel`, which holds the device), the
  control channel (`WlanChannel`, which borrows it per call and wake) and the
  device's wake. The device's wake, every frame call and every control call
  run the frame path and then let the radio do its device's own work
  (`Radio::serve`) and report (`Radio::report`, which does none), so an
  EAPOL frame the frame path diverted, a frame or event a control call met
  while it waited on the device, or what waits on a bus no stack drains, is
  not left waiting for another interrupt. A radio's service reads its bus
  into the stack's ring directly. Opening or closing
  the controlled port is a control call no interrupt reports, so before each
  park the frame channel follows the link (`NetChannel::follow_link`) and the
  stack hears a new attachment at once rather than at its next timer. A radio
  holds back data, never its own events, while its completion sources are
  masked. A radio that drains its bus itself says so while frames remain
  (`Radio::busy`), and the loop serves whatever else is ready, then runs the
  device's wake again before it parks. Both channel nodes are published
  before the driver's node settles (`serve::publish_channels`).
- **Events** are posted in order to the attached instance's port and held
  while a refusal a wait lifts stands — room, or kernel memory on a timed
  retry; state events supersede their own kind, steps never fold, and past the
  bound the oldest is given up and counted. A port that is gone means the
  service is: the radio is let go (`Radio::detach`) rather than left joined
  with nobody supervising its handshakes. Every `Attach` starts afresh the
  same way, so a restarted service finds the radio idle.

## 4. The service (`wland`)

- **Radios** are driven one call at a time each, posted and reaped
  asynchronously (`call_post`/`call_reap` with a deadline), so a slow radio
  holds up neither another radio nor a client; a radio's event port admits
  only the driver serving its control channel (`port_admit`). A driver that
  refuses its facts or attachment, or is gone, leaves the radio lost until the
  device manager hands over its successor's channel.
- **Devices**: `devmgr` hands each radio's control channel under the name the
  stack has for its interface (`WlanDeviceRequest::Bind`, a frame of its own on
  `WLAN_ENDPOINT`, admitted under `CAP_NET_ADMIN`); `wland` attaches, reads
  `Info`, and runs one engine per radio. A bind for a channel held under the
  same name is a no-op (the device manager re-offers everything when a service
  moves), under another name a rename; a name held on another channel moves to
  the new one, the driver having restarted. `Unbind` lets a departed radio go.
- **Store** (`/System/Settings/Wireless`, owner `wland`, mode 0700): one binary
  document, `known` (mode 0600, replaced whole by `tairix_rt::replace_file`),
  holding the private-address secret drawn once, each radio's power by its own
  address in the order last set (at most 64, the radio set longest ago given
  up), and the known networks (SSID, family, auto-join, hidden, private
  address, WPA3-only, and the passphrase as typed). Its decoder is total and
  canonical — bounded lengths, defined flags, each radio once, networks in
  ascending order, nothing unread — and fuzzed. A damaged document is set
  aside as `known.damaged.<random tag>`, never overwriting one; until the store
  is read, no request that reads or changes it — a join, the remembered
  networks, a setting — is accepted (`Busy`). Secrets live in wiped buffers; a PSK's
  PMK and an H2E `PT` are derived once per network and cached wiped.
- **Policy** from `system.conf` (`lib/sysconfig` `wireless.*`), followed on the
  `Configuration` notice: `control` (`seat`|`admin`), `country` (ISO 3166
  alpha-2 or `world`), `private-address` (the default for a network new to the
  machine; a join may ask for the private address or the radio's own instead,
  `JoinFlags::PRIVATE`/`HARDWARE`).
- **Authority**: per request, from the kernel-attested origin: administrator,
  or the seat holder (the display lease's login session, followed through the
  `DisplayLease` notice the kernel lets `wland` observe). A refusal is a typed
  error and an audit record.
- **Attachment**: on a port opened after a fresh association `wland` hands the
  driver the attachment — a roam or a new one, and the network's identity
  (keyed per boot) — which the driver reports to the stack.
- **Observability**: `NoticeTopic::Wireless` counts every change a surface
  shows, a count for each listing (`WirelessMoves`: the radios, the networks
  in range and the one joined, what is remembered), resumed past the counts
  the kernel holds when the service starts again; `NET_WIRELESS_STATE` (`CAP_SYSINFO_GLOBAL`, audited) through the
  broker; `state:net/<iface>/wireless/{state,ssid,bssid,signal,channel,security}`.
- Readiness after its endpoint binds; a watchdog heartbeat; restart on failure.

## 5. The client protocol (`wlan-v1`) and `lib/wlanclient`

- `Access`, `Interfaces` (each radio's whole status with its bands and
  address, so one listing reads every radio), `Status{iface}`, `Scan{iface}`,
  `Networks{iface}`, `Join{iface, ssid, security, hidden, save, autojoin,
  private, passphrase}`, `Disconnect`, `Known`, `Forget`, `SetAutojoin`,
  `SetPrivate`, `SetRadio`. A listing is answered whole in one reply, bounded
  by its `Listing` (the radios the service can follow, a radio's access-point
  table, the store), so it is one reading, never pages of different ones.
- A surface's trip reads the radios every time and the networks and what is
  remembered only when their counts moved, a reading that failed, or another
  radio's networks; a trip carrying commands reads everything they may have
  moved (`trip::Desk`).
- A join answers at once with an attempt number; its outcome is read from the
  status after the notice moves. No request blocks on the radio: every request
  is answered within `WLAN_ANSWER_WITHIN_NS`, every join settles within
  `JOIN_SETTLE_NS` (the engine bounds each attempt by it), and a scan asked for
  finishes within `SCAN_SETTLE_NS`, counted by `WlanStatus::scans` whether it
  read results, ran out its deadline or was dropped.
- Which passphrase a network takes is one rule in the ABI
  (`SecurityClass::admits`, `is_psk_passphrase`, `is_raw_psk`), shared by the
  engine's profiles and `wland`'s join, which refuses a passphrase no access
  point of the network as last seen can use.
- `lib/wlanclient`: the request builders over wiped buffers, the listing reads,
  the `Transport` seam and its bounded call behind `program`, `WlanError` (a
  service unreachable, a refusal, an answer out of shape) and the one wording
  of it and of every join failure, and the one spelling of a network's name
  (`ssid_shown`/`ssid_parse`, a name's edge spaces escaped) and its
  imitation mark (`ssid_mixes_scripts`).

## 6. The stack follows the link (W7)

- **The device states the link.** `DeviceFacts` carries the `medium`
  (Ethernet, Wireless), `mac` (the address frames carry) beside `permanent`
  (the device's own, which `match.mac` binds and the stack recognises a
  returning device by), and the `attachment`: a generation and, where the
  device knows it, the network attached to and whether it roamed there. Only
  the link, its attachment and `mac` may change while a channel lives
  (`same_device`). Every `ServiceReport` carries the link and the generation
  (`LinkReport`); a wire bumps it on every link-up, a loss its driver learned
  of between two reports included (`WiredAttachment`). The interface's kind
  is its device's medium.
- **A frame belongs to one attachment.** Every frame-ring slot carries the
  generation its frame was built for or heard on, and every push and pop
  names one: the stack's engine stamps what it builds with the attachment its
  state belongs to, a driver takes only frames for the attachment it is on
  and stamps what it delivers with it, and the stack takes only frames heard
  on its own. A driver settles its link before it moves a frame, and what it
  received before a new attachment is discarded. A returning device numbers
  its attachments afresh, so its stack is detached — as on a link that is
  down — until it rejoins.
- **Down.** Nothing is sent and nothing that counts what it sent moves — DAD,
  router solicitation, membership reports, the DHCP clients'
  retransmissions, neighbour probes; a tentative address stays tentative;
  lifetimes run on. Coming back on the attachment it had, what was due goes.
- **A new attachment** (`Stack::rejoin`, decided by `netstack` against the
  attachment its state was built on): a **roam** — the next generation, a
  roam, the same known network and address — keeps everything and announces
  it; another known network, or another address, is a **fresh start** —
  leases, SLAAC and temporary addresses, routers, neighbours and path MTUs
  dropped, the link-local formed from the new address, the DHCP clients
  started over under it; anything else **revalidates** — the same drops but
  the addresses kept and re-checked by DAD, routers solicited, DHCPv4
  INIT-REBOOT, DHCPv6 Confirm (`plans/DHCP.md` D7). Every group is reported
  again. Only an address held by configuration is announced at once.
- **Nothing links one network to the next.** Every rejoin but a roam redraws
  the IP identification key and counters (`tairix_net::ident`: per-flow
  counters, RFC 7739); TCP timestamps count from a per-connection offset; ISNs
  and ports are already random per connection; the DHCP client identifier and
  DUID follow the address frames carry. The stable IPv6 identifier is the
  EUI-64 of that address — per network under a private address, the hardware
  address's otherwise until stable-privacy identifiers land
  (`plans/NETWORK.md` N20).
- **Restarts.** A driver that restarts publishes its channel as a newer node
  under the same device; the device manager, keying hand-offs by channel node,
  hands the new one over under the interface's name, and the stack recognises
  the device at its place in the hardware tree by its permanent address, or
  by the place alone where drivers chose that address, and moves the
  interface onto the new channel, which then rejoins. A device that leaves has
  its channel let go (`UnbindDriver`) and its interface waits, down, for it to
  return. A channel that stops serving takes the link down until a driver
  binds again. A relaunched stack is offered every channel and configuration
  again when the device manager sees the `Services` notice. The kernel does
  not retire an ended driver's published nodes (`plans/OPEN-DEFECTS.md`
  D1271); the binders cope with the stale node each restart leaves in the
  tree.
- **One name grammar.** `validate_if_name` — lowercase letters, digits, `-`
  and `_`, beginning with a letter or digit, at most sixteen bytes — is the
  rule `network.conf` and the wire share, so a document can name no interface
  the stack would refuse.

## 7. The command (`wifi`)

`wifi [status|scan|list|connect|disconnect|known|forget|autojoin|private|radio]`
(`userland/apps/wifi`) — iwctl/nmcli-shaped where no GNU counterpart exists.
The passphrase is asked on the terminal with echo off (`ask_secret`), or read
from `--passphrase-file` under the one secret-file rule
(`tairix_rt::read_secret_file`, shared with the share commands' credentials
files); never on the command line. `scan` and `connect` wait on the notice,
armed before anything is read, and state how the scan or join ended. A name is
the secured network of that name unless `--open`; one out of sight and not
remembered is scanned for once. Advisory records on fd 3. Exit 0, or 1 with
the reason on standard error.

## 8. Desktop

- **What a surface may do** is the service's to say: `WlanRequest::Access`
  answers the caller's own standing (`WlanAccess`: none, read, control), so a
  surface draws a control it may not use as denied rather than finding out by
  being refused. Who is at the machine moves with the display lease and the
  policy, and either moving moves the Wireless notice.
- **Taskbar**: the bar speaks for one radio — the one joined, else joining,
  else the first on, else the first. The network signal is the wired glyph
  while an interface that is not wireless is connected, and otherwise the
  radio's: its strength in four steps, joining, on and joined to nothing, or
  off. The readout names the network, its signal, security and channel above
  the addresses. A primary press opens the Wi-Fi panel: the radio's toggle,
  what it is doing with *Disconnect*, the nearby networks (strength, the
  secured mark, connected or known), *Other Network…* and *Wi-Fi Settings…*
  (Settings at `wifi`); opening it asks for a scan. A primary press with no
  radio stays claimed and inert, and the secondary menu stays. Read-only
  access draws every control denied and says why.
- **Session**: one in-flight `wland` round trip on a worker, following the
  Wireless notice and the session's return to the screen. A known or open
  network is joined at once; a secured one not remembered, or *Other
  Network…*, opens the join window — a desktop window of its own, not a
  scrim, so the passphrase can be looked up elsewhere meanwhile — built on the
  shared form dialog: the name (editable only for another network, with its
  security), the passphrase in a `SecretField`, *Remember*. The secret is read
  by borrow as the join is sent and wiped with the window. A refused join, or
  one that fails, is raised as an alert naming why.
- **Settings** (*Networking › Wi-Fi*): the radio (a chooser where there are
  several), the connection and its details, the networks in range — one
  asking a passphrase opens it on rows beneath it, *Remember* beside it —
  *Other Network…* (name, security, passphrase), the remembered networks as
  one chooser and the chosen one's auto-join, private address and *Forget…*
  behind an alert whose destructive answer alone forgets it, and the
  administrator rows (`control`, `country` over the zone store's regions,
  `private-address`) staged through the one elevated `configure` run. Device
  scope: Settings asks `wland` on a worker, as the Sound pane asks `audiod`,
  over the same trip desk the session uses (`tairix_wlanclient::trip`), whose
  `Wanted::check` is the one rule what is typed for a join is held to on both
  surfaces. A reading that moves no row's shape is adopted in place, so a
  moving signal never disturbs a field being typed in; one that reshapes the
  pane keeps the keyboard on its row.

## 9. Hardware: the Raspberry Pi 4

- **The line**: the SDIO host (`mmcnr`, SPI 126) shares its level-triggered
  line with the EMMC2 floor. A kernel service's line admits only the drivers of
  nodes whose port states an interrupt gate (`IrqGate`: the two registers the
  device's interrupt is raised by — for SDHCI, the signal enables `0x38` and
  the status `0x30`), which the service maps when it binds. The kernel asks
  the host's gate at each fire, so the host is neither woken nor waited for on
  the disk's: it goes on polling the card, or sleeps between two commands,
  holding up no disk. The kernel shuts the gate when the host is left raising
  the line past `SHARE_HOLD_NS`, when a storm on the line is charged to the
  devices sharing it, and when a sharer's binding is released; the driver's
  next `irq_wait` answers `Silenced`, audited, and the driver turns its
  interrupt on again, its binding standing. Until it is told, the kernel shuts
  the gate again whenever the host raises the line, since the driver could open
  it; a driver charged `STRIKES` storms within `STRIKE_WINDOW_NS` loses its
  binding and is ended. The floor, with no request outstanding, turns its own signal enables
  off and holds the line for no fire, so the card's interrupts reach the SDIO
  host while the disk is idle; the host lets the line go with `irq_rearm` once
  it has serviced the card, whether it waited for the fire or read the card's
  answer first. A user driver can then never starve, or take into quarantine,
  the root disk's interrupt (`docs/src/security/irq.md`).
- **`lib/sdhci`**: the standard layer both hosts share; the floor keeps its
  SD-memory ladder. Quirks are data: 32-bit-only access (the transfer-mode
  word written with the command), capabilities a driver states in place of
  registers that misstate them (the base clock from the clock link), a
  High Speed enable kept clear, and register writes spaced two SD clock cycles
  apart, which the SDIO host's controller loses when they come sooner. The
  card's interrupt is masked by its status enable as well as its signal, since
  only that clears what the controller latched. The SDIO host's controller has
  no capability registers and no SDHCI DMA engine: its driver states a 1024-byte
  buffer and High Speed, and the data port moves its transfers.
- **The SDIO host** binds `brcm,bcm2835-sdhci`; the base clock is the EMMC
  clock its link names, which the clock manager describes to it (it holds
  `CAP_IPC_ENDPOINT` to ask); the card is brought up at 50 MHz in 4-bit mode;
  the card node is published with `HwMatchKey::sdio(vendor, device)` and the
  `sdio-v1` endpoint.
- **`sdio-v1`**: batched CMD52/CMD53 over a shared region the host makes and
  the card's node grants, as the USB host controller grants an interface's
  buffer; function enable and block size; the card interrupt answering a
  posted wait, armed only while one is posted. The endpoint is a device
  channel of the host's node bound restricted to its grant, so only the
  driver bound to the card node can call. Function 0 is the host's: a driver
  reads it all but writes only the interrupt enables, a function abort and
  the vendor-unique registers (`common_write_admitted`).
- **Pins**: the firmware leaves GPIO 34–39 as inputs; the image's `config.txt`
  sets them to SD1 (ALT3, no pull on CLK, pull-up on CMD/DAT0–3), the way it
  already sets the audio jack's. WL_ON is asserted by the firmware (the pinned
  device tree carries no power sequence).
- **Firmware**: `Firmware/` beside `Run` in the driver's bundle, which the
  store walk never takes for an image. The store grants the firmware endpoint
  (`DRIVER_FIRMWARE_ENDPOINT`, `lib/abi` `driver::firmware`) only to a driver
  it loads from a bundle carrying firmware, records which bundle that process
  runs per node (a reload replaces the entry, an unload forgets it, a node
  that has left drops it), and answers a ranged read only from that bundle's
  `Firmware/`, a name being one plain component. The driver reads it whole
  through `RtDriverHost::read_firmware` and holds it to the size and SHA-256
  its own crate pins (`FirmwarePin`) — the pins the image build fetches
  against, into a cache keyed by digest, before planting each file beside
  `Run`.
- **brcmfmac**: recognition through ChipCommon and the AXI EROM (walked
  within the ROM's span), the ARM CR4 halted before its RAM is sized, firmware
  and NVRAM written to RAM and read back, the reset vector set, the HT clock
  held and KSO set, F2
  enabled; SDPCM with credit from every header (two frames kept for
  commands), flow control, read-ahead and superframes read whole, a malformed
  frame terminated and refused; BCDC commands each waited for on the card's
  interrupt within a bound; the event vocabulary through the extended mask,
  which reaches the external-authentication events (`Device`, `Sink`). The
  data path: the BDC header, EAPOL to `wlanchan` whatever the port, nothing
  else before the port opens, data beyond the frames held for the stack
  dropped so events behind it arrive. Station operations: escan (v1, or v2
  where `scan_ver` answers) into the BSS table, each result checked against
  its own lengths; joins open, PSK, PSK-SHA256 and SAE (`wpa_auth`, `auth`,
  `wsec`, then `mfp`; `sup_wpa` off; `wpaie`, which describes those settings
  and so follows them, the host's RSNE alone, so no `JOIN_ELEMENTS` and SAE by
  H&P; `join`), each reported with what `assoc_req_ies` says its request
  carried; host
  SAE relayed through `mgmt_frame`, event 188 and `auth_status` where `cap`
  names `sae_ext` (token by token); keys after every earlier EAPOL frame has
  gone, erased once sent; RSSI thresholds, country (the world setting
  restoring the firmware's own) with its channel list, power save, and the
  address a join or an unassociated scan is given. The scan and the join are
  recorded before the command starting them, which the firmware may report
  first. The radio's loop runs it again before parking while frames remain
  (`Radio::busy`).

## 10. Validation

- Host: vectors and unit suites per module; the supplicant, SAE and the station
  engine end to end against `tests/wlanap`; the channels' codecs round-trip and
  fail closed; `wland` against an in-process radio; the drivers against
  register- and protocol-level models; fuzz harnesses for every decoder.
- The simulated radio and its access points (`tests/wlanap::radio`) serve
  `wlanchan-v1` with the real authenticator and SAE responder and PMK caches;
  the engine's end-to-end tests and the QEMU driver run against the one model.
- QEMU: the fixture driver (`tests/integration/wlansim_program`) is planted at
  virtio-net's store path in the Wi-Fi image, so the one match binds it, under
  the empty `network.conf` that leaves its addressing automatic, and
  presents that radio, with a WPA2 network on 2.4 GHz and a WPA3 (H2E) network
  on 5 GHz whose LAN is the device's wire to the harness's DHCP peer. The
  console script signs in, scans with `wifi`, joins the WPA2 network with its
  passphrase asked on the terminal and pings the peer, then joins the WPA3
  network and pings again. PASS needs the script finished and the peer's
  verdict: two clients, one per network's private address, each leased and
  each heard from its leased address, and none turned away. A gate that
  confirms before the script is done does not pass. On all three targets.
- QEMU, the desktop (aarch64): the same radio under the graphical world
  (`wifi-desktop-root`). The pointer opens the Wi-Fi panel from the bar's
  network signal once the bar speaks for the radio and chooses the WPA3
  network once the panel lists it; the passphrase is typed into the join
  window once it takes its answers. PASS needs the scripts finished and the
  peer's lease to that network's private address.
- Real tree: the pinned Pi 4 device tree's walk gives the SDIO host its
  window, the EMMC2 host's line with the write that silences it, its DMA
  windows, the EMMC clock, and its card child
  (`kernel/arch/aarch64/tests/real_dtb_probe.rs`); the image's driver store
  ships the host and the radio with its pinned firmware.
- On metal: `plans/PI.md` P18.

## 11. Security

| Threat | Defence |
|---|---|
| Rogue AP downgrades security | RSNE in message 3 must equal the beacon's; transition networks join WPA3 when the AP offers it; WEP/TKIP/WPA1 refused |
| Key reinstallation (KRACK) | no key installed twice; replay counters monotonic |
| SAE timing/cache side channels | 40-round hunting-and-pecking with masked selection; constant-time QR, scalar and confirm checks; H2E preferred |
| SAE flooding | anti-clogging tokens honoured; bounded retransmissions and deadlines |
| Hostile frames and IEs | total, bounded, fuzzed decoders in `lib/wlan`; the driver validates firmware events |
| Data before authorisation | the controlled port: the driver admits only EAPOL until `wland` opens it |
| Remote users steering the radio | administrator or seat holder only; policy can require administrator |
| Location disclosure | scan results, SSIDs and BSSIDs readable only by the same principals |
| Tracking across networks | per-network private addresses; a fresh random address for each scan while disconnected; IP identification redrawn and TCP timestamps offset per connection, so the stack carries nothing from one network to the next |
| Secrets at rest / in memory | owner-only store, as safe as the root volume; wiped buffers; never in logs, notices or replies |
| Compromised firmware blob | pinned SHA-256 at fetch and at load; the radio sits behind the SDIO host; the line's interrupt gate bounds a wedged device |

Audit events (`wland`, 43 000–43 999): device bound, join requested/refused,
connected, disconnected (reason), an RSNE the radio wrote for itself,
credential failure, forget, policy applied,
request refused (caller, operation).

## 12. Bounds (fixed, validation)

SSID 32 octets; passphrase 8–63 (PSK) and 1–256 (SAE) octets; IEs per BSS
2304 octets; BSS table 128 entries; known networks 256; scan SSIDs 8, channels
64; EAPOL frame 2048 octets; SAE body 1024 octets; event queue 32 entries.

## 13. Not in this plan

802.1X/EAP and enterprise credentials, OWE, 802.11r/k/v, Wi-Fi Direct, access
point or hotspot mode, Bluetooth coexistence configuration beyond the
firmware's default, the Pi 5 and Pi 3 (no platform support), Intel/Realtek/
MediaTek radios. Each consumes the channels fixed here.

## 14. Layout

`lib/wlan`, `lib/wlanchan`, `lib/wlanclient`, `lib/sdhci`;
`userland/net/wland`; `userland/apps/wifi`; `drivers/network/brcmfmac`;
`drivers/bus/sdio/sdhci`; `tests/wlanap`; `tests/integration/wlansim_program`
and the vertical crates.
