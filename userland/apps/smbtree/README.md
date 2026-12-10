# `tairix-smbtree` — the hosts that offer shares, and a host's shares

Stability tier: **experimental**.

The `smbtree` command app (`plans/SMB.md` SMB10). With no operands it looks
for the hosts the network offers SMB shares from, through the catalogue of
storage (`tairix_discovery::catalogue`, `plans/ZEROCONF.md` Z8) — DNS-SD's
`_smb._tcp` instances and WS-Discovery's computers — for five seconds or `-t`,
and lists each under the workgroup or domain it said it belongs to, a host that
said none first, or with `-D` the workgroups and domains alone. With `HOST`
operands it signs in to each and lists its disk shares through the
network-share service (`lib/netshare`, `netshare-v1`), asking at the terminal
for each host's password in turn unless a credentials file `-A` holds the
account's.

## Usage

```
smbtree [-S | -D] [-t SECONDS]
smbtree [-a] [-U USER] [-W DOMAIN] [-A FILE] [-p PORT] [--] HOST...

  (no operands)              list the hosts that offer shares
  HOST...                    list each host's shares
  -S, --servers              the hosts beneath their workgroups (the default)
  -D, --domains              the workgroups and domains alone
  -a, --all                  the special shares (C$, ADMIN$) too
  -t, --timeout SECONDS      how long to look for hosts (1-60, default 5)
  -U, --user USER            the account, USER, DOMAIN\USER or DOMAIN/USER
  -W, --workgroup DOMAIN     its domain
  -A, --authentication-file FILE   read the account and password from FILE
  -p, --port PORT            the port SMB is served on (default 445)
  -h, -?, --help             show the short help
```

The output is a tree, one tab a level:

```
WORKGROUP
	\\OFFICE	192.168.1.135
\\office
	\\office\Photos	Family photos
```

Every peer-written name and remark is shown through the display-safety policy
(`tairix_util::utf8::shown`), and a host whose name mixes scripts as an
impersonation would is marked `[Name mixes scripts]`. What a listing leaves out
— hosts past a source's quota, the catalogue's bound, the special shares, a
share no mount could name, shares past the first 256 — is an `omission` record
on fd 3. Finding hosts never asks for a credential (`plans/ZEROCONF.md` §6.4);
naming a host is the choice that does. The exit status is `0` for a listing
written, `1` for a command line not understood, a network that could not be
searched or a host whose shares could not be listed (each said why on stderr),
and `2` for a terminal that failed.

## Structure

The crate is the pure `no_std` engine — parser, browse, listing, errors — over
injected seams (`Browser`, a discovery session and the clock; `Lister`, the
network-share service; the shared sign-in's `SignInSeam`, the account
directory, the credentials file and the password prompt; `lib/help`'s
`HelpSource`), host-tested against in-memory
fixtures, and the freestanding `Run` program, which wires
`tairix_discovery::RtDiscovery`, `tairix_netshare`'s client and credentials
file, `tairix_rt::io::ask_secret` and `tairix_help::BundleHelp` over the
inherited standard streams. It holds `CAP_NET`, which both services admit a
caller by, and browses the storage type alone (`browses = ["_smb._tcp"]`). No
`unsafe`, and no `unwrap`/`expect`/`panic!` in production paths.

See [`docs/src/userland/utilities.md`](../../../docs/src/userland/utilities.md).
