# File server (`smbd`)

`smbd` serves this computer's shared folders to other computers over SMB 3.
It is installed at `/System/Services/smbd.app/Run`, enrolled under its own
`smbd` account (uid 26, group `services`), and ships **off**: an administrator
turns file sharing on, and it requires `network-up`, so a stack relaunch takes
it down and brings it back. The design is `plans/SHARING.md`; the protocol
engine is [`lib/smb`](../lib/smb.md)'s server side; which folders are shared,
and with whom, is the shares document of [`lib/shareconfig`](../lib/shareconfig.md).

## The authority split

A client's bytes are a stranger's, so the process that parses them holds
nothing, and the processes that touch files hold only what the signed-in
account may reach.

| | Front | Protocol worker | File worker | Opener |
|---|---|---|---|---|
| Is | the service as started | the same binary in the kernel's sandbox spawn mode, one per connection | the same binary as the signed-in account, one per session | the same binary as the account, one per tree connect |
| Holds | the listeners and sockets, `CAP_NET`, `CAP_NET_BIND_PRIVILEGED`, `CAP_SANDBOX_SPAWN`, `CAP_SPAWN_AS_USER`, `CAP_SMB_SERVE`, `CAP_LOG_EMIT`; no filesystem access | two pipe ends and the sandbox allow-list | nothing: it narrows itself to an empty set before reading a request, and reaches only the share folders delegated to it | `CAP_FS_ACCESS` alone, narrowed to before it reads anything |
| Parses | only its children's frames, each read whole | every byte the client sends: SMB, NTLM, SPNEGO, DCE/RPC, each decryption | the front's typed frames | its own arguments |

- **The front starts only `smbd` itself.** `CAP_SPAWN_AS_USER` without
  `CAP_PROC_SPAWN` admits only a spawn of the caller's own attested program,
  so a front that is compromised cannot start anything else as an account.
- **The front issues every challenge.** The protocol worker asks for each
  sign-in's challenge; the front draws it, remembers it for that connection,
  and verifies a sign-in only against a challenge it issued and not yet used,
  so a captured exchange cannot be replayed through a worker.
- **The kernel verifies the sign-in** (`ntlm_verify`, gated on
  `CAP_SMB_SERVE`): no process ever holds an NT hash. A sign-in whose bound
  service names another host is refused, as is one from a source that has
  failed too often lately; the wait doubles from the login cooldown, and
  attempts made while waiting do not lengthen it.
- **The opener checks the shares document itself**, by its own
  kernel-attested account and groups, and delegates the folder no further
  than the document grants: a read-only share is delegated with a zero write
  ceiling, so the kernel refuses every change beneath it.

## Sessions, trees and files

- **One thread per connection** in the front, parked on its own wait-set over
  its socket, its protocol worker, its children's pipes and exits, and its
  inbox. What connections share — every open's sharing, every byte-range lock
  and the locks waiting, which sessions are signed in where, and each source's
  failed sign-ins — is behind one lock, never held across a call.
- **Share modes and byte-range locks** are Windows' (MS-FSA): the front admits
  each open to its file's sharing before the open changes anything, so a
  refused overwrite truncates nothing, and it refuses a read or write a lock
  covers before it reaches the file worker. They bind SMB clients; local
  programs' advisory locks are their own.
- **A session's file worker** serves its operations in order, on one wait-set
  over the front's pipe, its leases' breaks, the room each held-back operation
  waits for and the folders it watches. Names are matched as Windows matches
  them, ignoring case and keeping the case a file was made with. Attributes
  and a creation time a client sets are kept in the file's `user.smb.dos`
  attribute where its format keeps attributes; one that keeps none answers
  *not supported*. An open refused at admission leaves nothing it made.
- **Data passes through the front** between a connection's protocol worker
  and its sessions' file workers, a frame at a time in 64 KiB fragments, so
  each channel commits only a few fragments of memory however large the
  operation.

## Leases

A client's lease (`plans/LEASES.md`) rides on a kernel lease the file worker
holds through one of the lease's opens, so another process — a local program,
or another session's file worker — waits, at most 35 seconds, until the client
has let the caching go.

- **Granted only what the kernel holds.** A lease is promoted to the most the
  session's other opens of the file and the kernel leave: no caching beside
  another of the session's opens that writes, no write caching beside any, and
  only on a file the account owns, as a local program's lease is. An open that
  only reads caches no writes; one that writes while asking to cache reads is
  opened to read as well where the account may. A folder holds none.
- **Between the session's own keys** the worker arbitrates as the kernel does
  between processes: an open that reads breaks another key's write caching,
  one that writes breaks everything, and an unlink or rename breaks the handle
  caching. The operation waits, answered pending, for the client's
  acknowledgement.
- **A kernel break** becomes the client's break notice; its acknowledgement
  lowers the kernel lease to what the client keeps. One left unanswered for 35
  seconds, or that the kernel lowered itself, takes the lease to nothing.
- **The worker never waits on a lease.** An open, unlink or rename another
  process's lease holds back is refused at once and asked again when the
  kernel reports room on the file (a `LeaseRoom` member) or the break's bound
  has run, while every other request goes on; the client is answered pending.
- **A sharing violation** may be only opens a client keeps for caching
  (MS-FSA §2.1.5.1.2): the front asks every session holding the file open,
  on any connection, to break its handle caching, and judges the open once
  more when all have answered.
- **Keyed per session.** A lease key names one file. Leases are kept per
  session rather than per client GUID, because each session's opens are its
  own process's: two sessions of one client caching one file each hold their
  own lease, and each other's opens break them.

## Change notification

A folder open's watch starts with its first `CHANGE_NOTIFY` and lasts until it
closes; what changes between requests is held for the next, and a request
waiting is answered as soon as something its filter names happens. A name
made, linked or renamed into the folder is *added*, one changed in place
*modified*, one gone *removed* — the kernel's watch says which
(`docs/src/filesystem/watch.md`). A subtree watch follows up to 256 folders
beneath, arming each before listing it; a change it cannot see in detail, or
more than it can hold, answers `STATUS_NOTIFY_ENUM_DIR` so the client reads
the folder again. A storm of changes is answered at most every 100 ms.

## Its names and its announcement

The server names itself by the host name's first label — the system
identity's host name, which the machine configuration's `os.hostname` names,
`tairix` by default: that label upper-cased as its NetBIOS name (fifteen
characters at most, hyphens kept), the label under `local` as its DNS name,
and those, plus a fully qualified host name, as the hosts a sign-in may name.
Where a conflict moved this computer's announced name on a network, peers
there reach it under the moved label, so each label its announcement stands
under, under `local`, is a host a sign-in may name too — as the discovery
service reports it, which believes only a label the engine's renaming leads
to. The names follow the host name and the announcement as they move; each
connection takes them as they stand when it is accepted.

Once both listeners are up a thread of the front publishes `_smb._tcp` on port
445 under the host label through [`discoveryd`](discoveryd.md), which
announces it only on networks whose `discovery.mode` is `publish`: the
discovery service admits a publication only for a port its publisher already
serves, and the image grants `smbd` the type, which is reserved. The thread
parks on its discovery session, the `Services` notice and the `Configuration`
notice. It publishes again when a `Services` notice finds its session gone —
the discovery service restarted — when the session's news was lost, or when
the host name moves; asks again a second after the account's publishing rate
refuses it, and after a wait doubling from one second to 64 when a
publication fails for want of something; gives up only when the service
refuses it outright; and stops when its listener closes.

## Bounds

- At most 64 connections that have not signed in; past half of that, a new
  one is dropped at random, likelier the fuller it is.
- A connection must sign in within 30 seconds; sessions, trees, opens and
  credits per connection are the engine's fixed bounds, and at most 512 of a
  connection's requests wait answered pending.
- A watch holds at most 4096 changes for its next request and follows at most
  256 folders of a subtree.
- At most 4096 byte-range locks per open, and 4096 sources of failed sign-ins
  remembered, the oldest forgotten first.

## Events

| Id | Event |
|---|---|
| 42000 | The server is listening |
| 42001 | A part of the server could not start |
| 42002 | A connection was accepted |
| 42003 | A connection was refused before it was served |
| 42004 | A connection ended |
| 42005 | A client signed in |
| 42006 | A sign-in was refused, and why |
| 42007 | A tree was connected |
| 42008 | A tree connect was refused |
| 42009 | A tree was withdrawn by a changed shares document |
| 42010 | A session ended |
| 42011 | The shares document could not be read |
| 42012 | A worker ended |
| 42013 | File sharing is announced on a network, and under which label |
| 42014 | Other computers claimed every name file sharing was offered under on a network |
| 42015 | The discovery service refused the announcement, which is not asked again |
| 42016 | Announcing failed for now, and is asked again on the next news |
