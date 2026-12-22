## NAME

wifi — show and change this computer's Wi-Fi

## SYNOPSIS

`wifi [status] [-i <iface>]`

`wifi scan [-i <iface>]`

`wifi list [-i <iface>]`

`wifi connect <network> [-i <iface>] [--hidden] [--open] [--no-save] [--no-autojoin] [--private | --hardware-address] [--passphrase-file=<file>]`

`wifi disconnect [-i <iface>]`

`wifi known`

`wifi forget <network> [--open]`

`wifi autojoin <network> on|off [--open]`

`wifi private <network> on|off [--open]`

`wifi radio [on|off] [-i <iface>]`

## DESCRIPTION

`status`, the command when none is given, shows each Wi-Fi interface: whether
it is off, idle, scanning, joining, connected or disconnecting and, for the
network joined, its name, its security, the signal in dBm and as a quality,
the channel and band, the access point, the address joined from — the
network's private address or the interface's own — and the transmit rate. A
join that failed is shown with the reason.

`scan` asks the interface to scan, waits for the scan to finish and lists what
it found; `list` lists what the last scan found without scanning, in the order
the desktop lists them: the one joined, the remembered ones, the rest this
computer can join, then those it cannot, each by its signal bars and then its
name. Each network is one row: `*` marks the one joined and `+` a remembered
one, and a `!` after either marks a name that mixes scripts as an imitation
would, which may not be the network it looks like; then come the strongest
signal in dBm, its quality, the security, the bands it was heard on and,
last, its name, which is the rest of the row.

`connect` joins a network and waits to say how the join ended. The network in
range of that name is joined: the secured one when a secured and an open
network share the name, unless `--open` is given. A network out of range but
remembered is looked for; one neither in range nor remembered is scanned for
once. A network that hides its name is joined with `--hidden`, as a secured
one unless `--open` is given.

A secured network's passphrase is asked for with echo off, or read from the
file `--passphrase-file` names: a regular file of your own that no one else
may read or write, holding the passphrase on its one line. A remembered
network is joined with the passphrase it was remembered with, unless a file
gives another. A WPA2 network takes 8 to 63 ASCII characters, or 64
hexadecimal digits; a WPA3 network takes a password of up to 256 octets.

A network that is joined is remembered and joined again on its own when in
range, unless `--no-save` or `--no-autojoin` says otherwise. It is joined
from its private address, an address made for that network alone, unless the
machine's settings say otherwise or `--hardware-address` asks for the
interface's own.

`disconnect` leaves the network joined; nothing is joined on its own again
until a join is asked for or the radio is turned off and on again. `radio`
shows whether each interface's radio is on, or turns one on or off; the radio
stays as it was set across restarts.

`known` lists the remembered networks: the security of each, whether it is
joined on its own, whether from its private address, and whether it hides its
name. A passphrase is never shown. `forget` forgets one, `autojoin` turns
joining it on its own on or off, and `private` turns joining it from its
private address on or off; the secured network of the name given is meant,
unless `--open` is given.

A command that acts on an interface acts on the only one; on a computer with
more than one, `-i` names it. A network's name is written as the listings
write it: as text, but with a backslash doubled and any octet that is not
text, could act on a terminal, or is a space leading or trailing the name, as
`\xHH`.

Who may change Wi-Fi is the wireless service's decision: the person at this
computer — the login holding its screen or, while no login holds it, one at
its text console — and an administrator from anywhere. The machine's setting
`wireless.control` can leave changes to administrators alone; `configure` sets
it, with `wireless.country` and `wireless.private-address`.

On standard information (fd 3) `wifi` writes a `schema` record when a name it
printed holds an escaped octet, a `suggestion` record when the radio is off or
a remembered passphrase was refused, and a `context` record when an open
network shares the name of the secured one being joined.

## OPTIONS

- `-i IFACE, --interface=IFACE` — the interface to act on, as `wifi status` names it.
- `--hidden` — with `connect`, the network hides its name: probe for it by name.
- `--open` — the open network of the name given, rather than the secured one.
- `--no-save` — with `connect`, do not remember the network.
- `--no-autojoin` — with `connect`, remember the network but do not join it again on its own.
- `--private` — with `connect`, join from the network's private address.
- `--hardware-address` — with `connect`, join from the interface's own address.
- `--passphrase-file=FILE` — with `connect`, read the passphrase from `FILE`.
- `-h, -?, --help` — show this command's own short help.
- `--version` — show the version, and exit.

## EXAMPLES

- `wifi` — show each interface's connection.
- `wifi scan` — scan, and list the networks in range.
- `wifi connect home` — join `home`, asking for its passphrase.
- `wifi connect --hidden attic` — join a network that hides its name.
- `wifi connect --passphrase-file=home.pass home` — join with the passphrase kept in `home.pass`.
- `wifi autojoin cafe off --open` — stop joining the open network `cafe` on its own.
- `wifi radio off` — turn the radio off.

## EXIT STATUS

- `0` — the command completed; for `connect`, the network was joined.
- `1` — it was refused, failed, or could not be carried out, with the reason
  on standard error. A command line that was not understood exits `1` too.

## ENVIRONMENT

- `LANG` — the preferred locale for the short help (a BCP-47 tag such as `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
