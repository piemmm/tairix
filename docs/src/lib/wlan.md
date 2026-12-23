# `tairix-wlan`

`lib/wlan` is the IEEE 802.11 engine: everything a Wi-Fi station decides,
built pure so the wireless service (`wland`), the tests and the fuzz harness
run the same code (`plans/WIRELESS.md` §2). It performs no I/O and keeps no
clock and no randomness of its own: time is passed in, and every random value
is drawn through the `Rng` the caller injects — the service's CSPRNG, a test's
fixed stream. Its cryptography is `lib/crypto`'s (`ieee80211`, `sae`); nothing
here names a cryptographic crate.

| Module | What it is |
|---|---|
| `ie` | The information-element walk and the elements a BSS is read from. |
| `rsn` | The RSNE and RSNXE, a BSS's security class, and the negotiation of AKM, ciphers and management-frame protection. |
| `bss` | A BSS read from a radio's scan record, and scan results folded into networks. |
| `eapol`, `keys` | EAPOL-Key frames and their key data; the PTK, the MICs and key-data wrapping. |
| `supplicant` | The 4-way and group key handshakes. |
| `sae` | SAE's commit and confirm, and the PMKSA cache. |
| `profile` | The remembered networks, their credentials, and the address each is joined from. |
| `select` | Which network and BSS to join, and when to roam. |
| `sme` | The station management engine (`Station`) one radio runs. |
| `status` | The 802.11 status and reason codes the engine acts on. |

## Reading what the air says

Every byte from the air is hostile, so every decoder is total and bounded. The
element walk refuses a truncated element and stops at `MAX_ELEMENTS`; reading a
BSS refuses an element that is malformed or appears twice, since two RSNEs, two
SSIDs or two channels let a hostile beacon say one thing to one reader and
another to the next. An SSID is 0–32 arbitrary octets, never assumed to be
text.

A BSS's security class is `Open`, `Wpa2Personal`, `Wpa3Personal`,
`Wpa3Transition`, `Enterprise`, or `Unsupported` — WEP, TKIP and WPA1 are
recognised only to be refused. Negotiation picks the AKM (SAE, then
PSK-SHA256, then PSK), the pairwise cipher (GCMP-256 before CCMP-128 where
both ends have it), management-frame protection (required under SAE) and the
group management cipher, or refuses. A network is an SSID and a security
family; scan results fold BSSes into networks with the strongest signal, the
bands heard and the BSS count.

## The handshakes

The supplicant runs the 4-way handshake and the group handshake with the
key-reinstallation defences:

- **No key is installed twice.** A retransmitted message 3 is answered and
  installs nothing; a group or integrity key equal to the one installed is
  not installed again.
- **The replay counter only moves forward**, and nothing at or below a
  verified frame's counter is read.
- **An unauthenticated message 1 changes nothing in force**: the PTK it leads
  to is held aside until a message 3 verifies under it.
- **Downgrade is refused**: message 3 must carry the AP's RSNE and RSNXE byte
  for byte as its beacon did.
- **Message 2 repeats what the association request carried**, as the radio
  reports it, since an AP ends the handshake over any difference and a full-MAC
  radio may have written an RSNE of its own. A request naming other suites than
  the join chose, or offering no management-frame protection where the join
  requires it, ends the join; one that leaves out protection only offered joins
  without it (`Negotiated::as_sent`). The service is told of both elements
  (`StationEvent::RequestRewritten`).
- A Transition Disable element ending WPA3 transition marks the network
  WPA3-only, never again joined with a PSK.

SAE runs over group 19: hash-to-element where the AP's RSNXE advertises it,
hunting-and-pecking otherwise, both constant-time in `lib/crypto`.
Hash-to-element needs the station's RSNXE in its association request, since
message 2 repeats what the request carried, so a radio that sends the RSNE
alone (no `DeviceFeatures::JOIN_ELEMENTS`) joins by hunting-and-pecking, and
a BSS admitting hash-to-element alone another way or not at all. An
anti-clogging token is echoed once per commit; any other group ends the
attempt; a commit reflecting the station's own is discarded; the confirm is
checked in constant time; a frame is retransmitted every 300 ms, at most five
times. The PMKSA cache (32 entries, twelve hours) lets a later association
offer its PMKID and skip SAE; an AP that no longer holds it answers status 53
and SAE runs again.

## The station engine

`sme::Station` is one radio's engine: `Off`, `Idle`, `Scanning`, `Joining`,
`Connected`, `Disconnecting`, `Faulted`. Commands, the radio's events, the
replies to its requests and the clock go in through a `Ctx` (the time, the
CSPRNG, the remembered networks, an unsaved join's profile); out come
`wlanchan-v1` request frames in wiped buffers, each with the `Purpose` its
reply is handed back with, events for the service, the next instant it must be
woken at, and the status `wlan-v1` reports.

- **Joins are numbered.** Every request and event about a join names it, and
  an event about any other is ignored, so nothing a radio reports late about
  an abandoned join is credited to the next.
- **No recursion.** Every automatic join is chosen on a timer tick, never
  inside the step that ended the last, so a run of failures cannot recurse and
  each outcome reaches the service before the next choice.
- **Scanning** happens on radio-up, on demand, and while idle with an
  auto-join network remembered, backing off from 10 s to 5 min; never while
  connected but to roam. Unjoined, hidden networks are probed for by name, in
  turn when they outnumber the radio's slots, and each scan goes from a fresh
  random address; a radio that cannot set one only listens unless a hidden
  network must be asked for. Joined, a scan names the joined network alone,
  and only when it is hidden.
- **Selection** takes the BSSes of auto-join networks whose security
  negotiates with the radio and the remembered credential. A secured
  network beats an open one whatever the signals, so a spoofed open network
  never outbids a secured one; then one above −80 dBm beats one below; then
  SAE beats a PSK; then the signal, with 10 dB for 5 and 6 GHz; then the
  lower BSSID. A BSS that failed is passed over for 60 s,
  doubling to 10 min; a network whose credential failed three times in a
  row (`CREDENTIAL_STRIKES`) is not joined on its own again until the
  credential changes.
- **Join paths**: open, host PSK, host SAE (relayed through the radio), a
  cached PMK, and SAE offloaded to a radio that cannot relay it — the only
  path on which the password leaves the engine. Each stage has a deadline. A
  handshake frame that arrives before the word of its association is held for
  it, a radio's frames and events taking separate paths.
- **Supervision and roaming.** A link the AP ends or loses is rescanned and
  rejoined through selection; an explicit disconnect stops auto-join until the
  next join, radio-on or resume. Below −72 dBm a background scan backs off
  from 20 s to 5 min, and a BSS of the same network at least as secure and
  8 dB better is joined as a roam, so the stack keeps its addresses.
- **Failures** are classified for the person who asked: wrong passphrase, not
  found, refused (with the network's code), no answer, unsupported security,
  device fault, superseded, lost, and a security check that failed. A PSK
  handshake the AP ends after message 2 is a wrong passphrase, unless the AP
  gives the elements as its reason.

## Private addresses

Each network is joined from a stable locally administered address derived for
it alone from the installation's private-address key and the radio's own
address, so the machine cannot be followed from network to network; a network
may instead be joined from the radio's own address. A remembered passphrase's
keys — the PSK's 4096 PBKDF2 rounds, SAE's `PT` — are derived when first
needed and kept, wiped with the profile.

## Tests

Unit suites per module; the cryptography beneath is proven against the IEEE
802.11 Annex J vectors in `lib/crypto`. The supplicant, SAE and the station
engine run end to end against the access point
in `tests/wlanap` — its authenticator, SAE responder and PMK cache, reached
through the real `wlanchan-v1` server as the service reaches a radio — across
every security path, retransmission, forged and replayed frames, roaming and
failure. `fuzz_wlan_engine` drives every decoder, the supplicant, the SAE
initiator and the station engine under hostile frames, events and replies.
