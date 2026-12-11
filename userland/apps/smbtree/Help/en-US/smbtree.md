## NAME

smbtree — list the hosts the network offers shares from, or a host's shares

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

With no operands, looks for the computers on your network that offer file
shares — those that advertise one over multicast DNS, and Windows computers
that announce themselves over WS-Discovery — for five seconds, or as long as
`-t` says, and lists each one it finds as `\\name` and where it is reached,
its address or its host name, beneath the workgroup or domain it says it
belongs to. A host whose name mixes writing systems the way an impersonation
would is marked `[Name mixes scripts]`. Looking for hosts never asks for a
password, and mounts nothing. With `-D`, only the workgroups and domains
are listed.

With `host` operands, signs in to each host and lists its disk shares beneath
it, as `\\host\share` and the description the server gives it. A host is
written `host` or `//host`; an IPv6 address is written in brackets, with the
link a link-local address is on: `[fe80::1%eth0]`. The account is the one
`-U` names, else the one an `-A` credentials file names, else your own. A
password is asked for at the terminal for each host in turn, at a prompt
naming it, with nothing shown as it is typed, unless the credentials file
holds the password for that account; a password is never given on the
command line, and one typed is read only from a terminal.

Every session is encrypted, with SMB 3.0 or newer: a server offering less, or
only guest access, is not listed, and `smbtree` says why. The special shares a
server keeps for its administration (`C$`, `ADMIN$`) are listed only with
`-a`. Names and descriptions are written by the server, so a character that
would be invisible or could change the terminal is shown as the replacement
character (U+FFFD).

What a listing leaves out — hosts past the most one source may show, the
special shares, a share whose name no mount could take, shares past the
first 256 — is said on the standard information stream (descriptor 3), never
left out silently.

## OPTIONS

- `-a, --all` — list the special shares (`C$`, `ADMIN$`) too.
- `-S, --servers` — list the hosts beneath their workgroups and domains,
  as with no option.
- `-D, --domains` — list only the workgroups and domains the hosts belong
  to.
- `-t, --timeout <seconds>` — how long to look for hosts, from 1 to 60
  seconds; 5 when not given.
- `-U, --user <user>` — the account to sign in as, `user`,
  `domain\user` or `domain/user`.
- `-W, --workgroup <domain>` — the account's domain.
- `-A, --authentication-file <file>` — read the account, its domain and
  its password from `file`: lines of `username=`, `domain=` and
  `password=`. The file must be your own, and readable and writable by
  no one else (mode `0600`).
- `-p, --port <port>` — the port the hosts serve SMB on; 445 when not
  given.
- `-h, -?, --help` — show this command's own short help.

## EXAMPLES

- `smbtree` — list the hosts on the network that offer shares.
- `smbtree -D` — list the workgroups and domains on the network.
- `smbtree office` — list the shares of `office`, signing in as you.
- `smbtree -a -U ada -W OFFICE office` — list every share of `office`,
  the special ones too, as `ada` of the `OFFICE` domain.
- `smbtree -A nas.credentials nas.local` — list the shares of
  `nas.local`, the account and password read from a file.

## EXIT STATUS

- `0` — the listing was written (or the short help was written).
- `1` — the command line was not understood, the network could not be
  searched, or a host's shares could not be listed.
- `2` — the terminal could not be written.

## ENVIRONMENT

- `LANG` — the preferred locale for the short help (a BCP-47 tag such
  as `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
