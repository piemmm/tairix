# `tairix-netshare` — the network-share client

`lib/netshare` is how a program lists an endpoint's shares, has one mounted,
withdraws a mount, and lists its own, through the network-share service over
[`netshare-v1`](../abi/netshare.md). Stability tier: **experimental**.

## Shape

- **`Client`** — the pure client over an injected `Transport`: `shares`,
  `mount`, `unmount` and `mounts`, one call each. A listing and the mounts
  borrow the client's reply buffer until its next request; a mount answers a
  `Mounted`, the pin the connection reported and the offer the caller attaches.
- **`Error`** — why a request did not succeed: refused by the protocol before
  it was sent (`Invalid`), no service running (`Unavailable`), a program
  without `CAP_NET`, which the kernel refuses (`NotPermitted`), the service's
  own reason (`Refused`), a request it could not read (`Unreadable`), the call
  failing (`Transport`), a reply it never sends (`Malformed`), or no memory for
  the reply (`OutOfMemory`). Its
  `Display` is the one wording of each reason, for every surface that reports
  one.
- **`credentials`** — the account a share is signed in to, the one sequence
  every command signs in by: `sign_in` settles the account an `Asked` names
  over a `SignInSeam` (the credentials file, the caller's own name, a
  password prompt) — the file read once and the account checked before any
  password is asked for — and hands a `Signer` to the requests, erasing all
  it read once they return, or answers a `SignInError` before anything is
  sent. `Signer::credentials(place)` hands each request its `Credentials`:
  the file's password, else one asked for at a prompt naming that place, so
  no server is sent a response to a password typed for another, the last
  one erased before the next is read. `SignInError`'s `Display` is the one
  wording of each reason for every command, and `CredentialsFileError`
  names a caller the kernel would not attest (`Unattested`) apart from a
  file it would not open. Its parts: `account` (a user named, else a credentials file's,
  else the caller's own; its domain named, else a `DOMAIN\user`'s, else the
  file's), `filed_password` (the file's password, only for the file's own
  account — its user, in the domain the sign-in states), `split_account`,
  and the credentials file — `parse` of its `key=value` lines (`username`,
  `domain`, `password`; a line out of shape, a `username` holding a `%`, a
  password with space around it beyond the one that may follow `=`, or one
  longer than `MAX_PASSWORD_LEN`, refuses the whole file, named by number,
  never by its text) and
  `admissible`, a regular file of the caller's own no one else may read or
  write. The prompt, on standard error, names the account and the place:
  `Password for ada on //nas/photos: `.
- **`RtTransport`** and **`RtSignIn`** (the `program` feature) — the
  service's endpoint, called through the kernel, and the sign-in made on the
  program's terminal: the credentials file read into a buffer erased when it
  drops, judged on the descriptor it was opened as for the caller the kernel
  attests (asked only when a file is named), at most
  `CREDENTIALS_FILE_MAX` bytes; the caller's own name from the account
  directory; the password read with echo off.

How a command line names a host and a share — `ShareHost` and
`ShareSource`, `//host/share` — is `netshare-v1`'s own, in `lib/abi`
([`netshare-v1`](../abi/netshare.md)), beside the spelling the mount table
shows.

## Guarantees

- The request, and the password in it, is built in a buffer erased as soon as
  the call returns, on every path. The caller's own copy of the password is
  the caller's to erase.
- The reply buffer is sized to the operation's bound (`Op::max_reply`), grown
  once and kept, so a program that lists shares again does not allocate again.
- An answer is accepted only for the request it answers: a refusal of another
  operation, or another operation's answer, is `Malformed`.
- A call waits for the network work the service does on it. An interactive
  surface makes it from a worker, never from its own loop.

## Tests

Host tests run the client against a scripted service: each request crosses as
the protocol encodes it, each answer is accepted only for its request, every
failure is reported as what it is, a request the protocol refuses is never
sent, and every failure states a reason of its own. The credentials module
is tested over every line a credentials file may hold, every account rule,
and a sign-in over a scripted seam: what it asks, in order, and that a
refusal hands nothing on.
