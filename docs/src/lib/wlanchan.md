# `tairix-wlanchan`

`lib/wlanchan` is the driver side of `wlanchan-v1`, the control channel every
Wi-Fi radio's driver serves the wireless service (`plans/WIRELESS.md` §3). The
wire codecs live in `tairix_abi::driver::wlan_channel`; this crate is the
server behaviour around them, written once so every radio driver shares it, as
[`tairix-netchan`](./netchan.md) is for the frame channel.

| Item | What it is |
|---|---|
| `Radio` | What a driver implements over its device: the facts (`Info`), scans, joins, the SAE relay (`AuthTx`, `AuthDone`), EAPOL out, keys, the controlled port, leaving, the radio switch, country, power save, the signal and its thresholds, `serve` — the device's own work, before it reports — and `report` — what the device met since it was last asked, with no device work of its own. |
| `WlanChannelServer` | The pure per-request handler: admission, decoding, dispatch to the radio, the reply frame. It performs no I/O and never holds the radio. |
| `Reports` | What a radio's operations report as they happen — a BSS heard, a handshake frame, a departure — into the results table and the events owed. |
| `table::BssTable` | The BSSes heard, paged out by `Results`. |
| `backlog::Backlog` | The one rule events held for the service are kept by — in a radio driver between reports, as at the port: what supersedes what, and what is given up first past the bound. |
| `owed::Owed` | The events posted to the service's port, held while the port has no room. |
| `serve_radio` | A radio driver's whole loop (bare-metal targets only). |

## Admission

Only the wireless service's account may call (`from_wireless_service`, on top
of the endpoint's `CAP_NET_RAW` restriction). `Info` and `Attach` are its to
make at any time; every other request is the attached instance's alone, so a
second or stale process of that account cannot steer a radio another instance
drives. Every `Attach` starts afresh: the attachment before it is let go and
its network left, so a restarted service finds the radio idle rather than
joined to a network nobody supervises.

## Results

The table is bounded by `BSS_TABLE_MAX` (128). A BSS heard again replaces its
own entry; when the table is full the BSS heard longest ago gives way, so a
flood of forged beacons cannot grow the driver; a BSS not heard for
`BSS_MAX_AGE_NS` (two minutes) is dropped as the next walk of the table
begins. Results are pulled a page at a time, never pushed, so a scan cannot
flood the service's port; entries keep the order they were first heard in, so
a walk neither skips nor repeats one.

## Events

Events go to the attached instance's port in order and are held while a
refusal a wait lifts stands — room on the port, or kernel memory on a timed
retry. An event that only states where something stands now (the signal, the
radio's power, a scan's end) supersedes one of its kind still held; a
handshake step never folds. Past `EVENTS_HELD` (32) the oldest handshake frame
is given up first, since its peer repeats it, then the oldest standing event,
and an outcome — a join's end, a departure, a fault — only when nothing else is
held; each is counted, and the station engine's own deadlines recover whatever
exchange a lost frame belonged to. A radio holds what it meets between reports
by the same rule (`backlog::Backlog`) and adds what it gave up to the count
(`Reports::lost`). A port that is gone means the service is: the radio is let go
(`Radio::detach`) rather than left joined with nobody to supervise its
handshakes.

Every key and credential a request carried is erased once served.

## The loop

`serve_radio` runs both of a radio's channels from one wait set: the frame
channel (`tairix_netchan::NetChannel`, which holds the device), the control
channel (`WlanChannel`, which borrows it per call and wake), and the device's
wake. Both channel nodes are published before the driver's node settles.

- The device's wake, every frame call and every control call run the frame
  path and then let the radio serve and report, so an EAPOL frame the frame
  path diverted, a frame or event a control call met while it waited on the
  device, or what waits on a bus no stack is draining, is not left waiting
  for another interrupt.
- Opening or closing the controlled port is a control call no interrupt
  reports, so before each park the frame channel follows the link
  (`NetChannel::follow_link`) and the stack hears a new attachment at once.
- A radio that drains its bus itself says so while frames remain
  (`Radio::busy`); the loop serves whatever else is ready, then runs the
  device's wake again before it parks.

Tests drive the server against a model radio: admission and the attached
instance, a restarted service's `Attach`, a scan paged out, the radio's
answers and refusals, the table's bound and ageing, the events' order,
superseding and bound, and a port that is full, short of memory, or gone.
