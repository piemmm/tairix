# Wireless service (`wland`)

`userland/net/wland`, installed at `/System/Services/wland.app` and enrolled at
boot with a thirty-second watchdog, owns the machine's Wi-Fi: one station
engine (`lib/wlan`) per radio, the networks the machine remembers, and the
machine's Wi-Fi policy. It serves `wlan-v1` on `WLAN_ENDPOINT` to the `wifi`
command, the desktop's network panel and Settings, all through
`lib/wlanclient` (`plans/WIRELESS.md` §4).

## Radios

A radio's driver serves two channels: its frames over `netchan-v1` to the
network stack, and its control over `wlanchan-v1` to this service. The device
manager hands the control channel over as `WlanDeviceRequest::Bind` — the
endpoint, the hardware-tree node it was published as, and the name the stack
has for the radio's interface — under its `CAP_NET_ADMIN`.

For each radio the service binds an event port, admits to it only the process
serving that control channel (`port_admit`), asks the radio's facts, attaches
with the port, and starts the engine. Every call to the driver is posted and
reaped asynchronously with a deadline, one at a time per radio, so a radio
that is slow to answer holds up neither another radio nor a client.

| Hand-off | Answer |
|---|---|
| a channel already held, under its name | nothing changes |
| a channel already held, under a new name | the radio is renamed |
| a name held on another channel | the old channel is let go and the new one served: the driver restarted |
| `Unbind` of a channel held | the radio is let go; `NotFound` for one not held |

A driver that refuses the facts or the attachment, or is gone when it is
called, leaves its radio lost — off, failed with `DeviceFault` — until the
device manager hands over the channel of the driver that replaces it.

## Who may ask what

| Caller | Reads | Changes |
|---|---|---|
| an administrator (`CAP_NET_ADMIN`), from anywhere | yes | yes |
| at the machine: the login session holding the display, or a login on an installed console while the screen is the console's | yes | while `wireless.control` is `seat`; refused `ReadOnly` under `admin` |
| the System Information broker (`CAP_SYSINFO_INTROSPECT`) | yes | no |
| anyone else | refused `PermissionDenied` | refused `PermissionDenied` |

Anyone may ask what they may do (`WlanRequest::Access`, answered `none`,
`read` or `control`), and learns nothing else by it: a surface draws a control
it may not use as denied rather than finding out by being refused. The display
lease is read from the `DisplayLease` notice, which the kernel lets the holder
of the wireless rendezvous observe; a lease that moves moves the radios' count
of `NoticeTopic::Wireless`, since who is at the machine may have moved with it.
Every refusal is audited.

`NoticeTopic::Wireless` carries a count for each listing (`WirelessMoves`): the
radios — one bound, renamed or lost, an engine's status moving, its power
kept, the lease or the policy moving; the networks in range — what a scan
found, the network joined, and what is remembered, whose marks the listing
carries; and what is remembered. A radio's engine that goes leaves its counts
counted, so none moves back, and a service started again resumes past the
counts the kernel holds, so every reader reads everything again. The
`Interfaces` listing carries each radio's whole status. Each listing is
answered whole, in one reply; the service follows at most `WLAN_RADIOS_MAX`
radios and refuses another with `NoSpace`, so the longest reply, which every
call is charged, is the remembered networks'.

## Joining

A join names the radio, the network (SSID and security family), the
passphrase, and flags: `HIDDEN`, `SAVE`, `AUTOJOIN`, and one of `PRIVATE` or
`HARDWARE` — with neither, a network new to the machine is joined as
`wireless.private-address` says. It answers at once with the attempt's number;
its outcome is read from the radio's status once `NoticeTopic::Wireless`
moves — the status's `asked` record, which keeps the last join a caller asked
for as it ended however soon the radio joins a remembered network on its own
— and every join ends, joined or failed, within `JOIN_SETTLE_NS` of being
taken: the engine bounds each attempt by it, a join waiting behind a leave the
radio never finishes included. A network remembered is joined with
its stored passphrase when none is given; one given is used for this join and,
with `SAVE`, replaces the stored one once the join succeeds, every other
remembered setting kept. A network whose access points end WPA3 transition is
remembered as WPA3 alone, from the join that learns it, and no later join
offers it a PSK. A passphrase that
no access point of the network, as the radio last saw it, can use
(`SecurityClass::admits`: WPA2 takes 8 to 63 printable ASCII characters or a
raw PSK, WPA3 any password) is refused `LengthOutOfRange` at once;
a network out of sight is looked for. Nothing is remembered from a join that
fails.

## The store

`/System/Settings/Wireless/known`, owner-only, one binary document replaced
whole by `tairix_rt::replace_file`, so a crash leaves the old document or the
new: the private-address secret, each radio's power by its own address (at
most 64, the radio set longest ago given up), and the remembered networks with
their settings and credentials. Its decoder is
total and canonical and is fuzzed (`fuzz_wland_store`). A document that does
not decode is moved aside to `known.damaged.<tag>`, a random tag never reusing
a name, and the store begun afresh; until the store is read — the root volume
mounts after the service starts — a request that reads or changes it (a join,
the remembered networks, any setting) is refused `Busy`.

Passphrases are as safe at rest as the root volume and no safer: the store is
not encrypted with a key kept beside it.

## Policy

From `system.conf`, followed on the `Configuration` notice:

| Key | Values | Effect |
|---|---|---|
| `wireless.control` | `seat` \| `admin` | whether whoever is at the machine may change its Wi-Fi |
| `wireless.country` | `world` \| an ISO 3166 code | the regulatory rules every radio applies |
| `wireless.private-address` | `on` \| `off` | the address a network new to the machine is joined from |

A store not yet served stands for the documented defaults. Until a policy is
in force — the configuration unread, or refusing to be read — the service acts
as under `admin`, the world's rules and private addresses: it fails closed.

## Observability

Every change a surface shows moves `NoticeTopic::Wireless`.
`NET_WIRELESS_STATE` lists every radio's status through the System Information
broker, and `state:net/<iface>/wireless/{state,ssid,bssid,signal,channel,security}`
reads one value of it.

## Audit events

| Id | Meaning |
|---|---|
| `43000` `READY` | the rendezvous is bound and the service serves |
| `43001` `DEVICE_BOUND` | a radio was handed over (`iface`, `channel`) |
| `43002` `DEVICE_UNBOUND` | a radio's device left (`iface`) |
| `43003` `DEVICE_LOST` | a radio's driver refused it or stopped answering (`iface`, `error`) |
| `43004` `DEVICE_FAULT` | a radio failed (`iface`, `code`) |
| `43005` `JOIN_REQUESTED` | a join was asked for (`iface`, `ssid`, `uid`) |
| `43006` `REQUEST_REFUSED` | a request was refused for who asked (`uid`, `op`, `error`) |
| `43007` `CONNECTED` | a radio joined a network (`iface`, `ssid`, `bssid`, `roam`) |
| `43008` `DISCONNECTED` | a radio left a network (`iface`, `ssid`, `reason`, `by_peer`, `requested`) |
| `43009` `CREDENTIAL_FAILED` | a join failed on its passphrase (`iface`, `ssid`, `failure`, `code`) |
| `43010` `JOIN_FAILED` | a join failed otherwise (`iface`, `ssid`, `failure`, `code`) |
| `43011` `FORGOTTEN` | a remembered network was forgotten (`ssid`, `uid`) |
| `43012` `POLICY_APPLIED` | the machine's policy was applied (`control`, `country`) |
| `43013` `STORE_DAMAGED` | the store could not be read as a document (`error`) |
| `43014` `STORE_WRITE_FAILED` | the store could not be written (`error`) |
| `43015` `SETTING_REFUSED` | a radio refused a setting (`iface`, `error`) |
| `43016` `WPA3_ONLY` | a network's access points ended WPA3 transition (`ssid`) |
| `43017` `REQUEST_REWRITTEN` | a radio's association request carried another RSN element than the join gave it (`iface`, `ssid`, `asked`, `sent`) |

SSIDs are logged as bytes, never as text a terminal could obey.
