# tairix-wlan

Stability tier: **experimental**.

The IEEE 802.11 engine (`plans/WIRELESS.md` §2): everything a station
decides, built pure so the wireless service (`userland/net/wland`), the tests
and the fuzz harness run the same code. No I/O, no clock, no randomness of its
own: time is passed in and every random value is drawn through `Rng`.

## Contents

- `ie` — the information-element walk, bounded and refusing a truncated or
  repeated element, and the elements a BSS is read from.
- `rsn` — the RSNE and RSNXE, a BSS's security class, and the negotiation of
  AKM, ciphers and management-frame protection.
- `bss` — a BSS read from a radio's scan record, and scan results folded into
  networks.
- `eapol`, `keys` — EAPOL-Key frames and their key data; the PTK, the MICs
  and key-data wrapping.
- `supplicant` — the 4-way and group handshakes: no key installed twice, the
  replay counter only forward, message 3's RSNE held to the beacon's.
- `sae` — SAE's commit and confirm over `tairix_crypto::sae`, anti-clogging,
  group rejection, retransmission, and the PMKSA cache.
- `profile` — the remembered networks, their credentials, and the private
  address each is joined from.
- `select` — which network and BSS to join, and when to roam.
- `sme` — the station management engine (`Station`) one radio runs:
  scanning, joins on every security path, supervision, reconnection, roaming.
- `status` — the 802.11 status and reason codes it acts on.

Every decoder of over-the-air bytes is total and bounded. The handshakes and
the engine are tested end to end against the access point in `tests/wlanap`;
`fuzz_wlan_engine` drives every decoder and the engine under hostile input.
`no_std` + `alloc`, no `unsafe`.
