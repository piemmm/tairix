# tairix-wland

Stability: experimental.

The wireless service (`plans/WIRELESS.md` §4), installed at
`/System/Services/wland.app`. It runs one station engine (`lib/wlan`) per
radio the device manager hands over, keeps the networks the machine joins,
applies the machine's Wi-Fi policy, and serves `wlan-v1` on `WLAN_ENDPOINT`
to the `wifi` command, the desktop and Settings.

- **Radios** arrive as `WlanDeviceRequest::Bind` from the device manager
  (`CAP_NET_ADMIN`): the service asks the radio's facts, attaches with an
  event port only that driver may post to, and starts its engine. Each radio
  has at most one call in flight, posted and reaped asynchronously, so a slow
  radio holds up nothing else. A rename, a driver restart (a new channel under
  the same name) and a departure are each handled in place.
- **Who may ask what**: an administrator anything, from anywhere; whoever is
  at the machine — the login session holding its display, or a login on its
  text console while the screen is the console's — reads, and changes while
  `wireless.control` is `seat`; the System Information broker reads. Everyone
  else is refused: the networks around a machine locate it.
- **The store** is one binary document, `/System/Settings/Wireless/known`,
  owner-only, replaced whole: the networks remembered with their
  credentials and settings, the private-address secret, and each radio's
  power. Its passphrases are as safe at rest as the root volume and no safer.
  A damaged document is set aside, never overwritten. Until the store is read
  nothing that would change it is accepted.
- **Policy** comes from `system.conf` (`wireless.control`, `wireless.country`,
  `wireless.private-address`), followed on the `Configuration` notice.
- **Notices**: every change a surface shows moves `NoticeTopic::Wireless`.

Audit events `43000..44000` (`tairix_wland::events`).
