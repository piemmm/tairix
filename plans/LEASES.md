# LEASES.md — Leases on open files, and the file server's caching

Binding under `AGENTS.md`. A **lease** lets the holder of an open file
description cache what it read and what it means to write, and tells it,
before anyone else is let in, when that caching must stop. It is what an
SMB server needs to grant its clients leases honestly (`plans/SHARING.md`
SH13): a local program opening a file a client caches waits, bounded, until
the server has broken the client's lease. The model is Linux's `F_SETLEASE`
with the break wait bounded, plus the handle level SMB's leases carry.

It consumes, and never contradicts, `plans/FILELOCK.md` (byte-range locks
stay advisory and separate: a lease is not a lock and grants nothing) and
`plans/OPENFILE.md` (the open file description and the node it pins).

## Ledger

| id | What it is | Status |
|---|---|---|
| L1 | The kernel lease: its levels, who may take one, what breaks it, the bounded wait a conflicting operation makes, the holder's wait-set source, `fs_lease` | done |
| L2 | `smbd`: SMB 3 leases in `lib/smb`'s server — lease contexts, states and epochs, break notifications and acknowledgements — held as kernel leases by the file worker | done |
| L3 | `CHANGE_NOTIFY` in `lib/smb`'s server, served by the file worker over `fs_watch` on directories reached through a delegated folder | done |

## 1. The kernel lease (L1)

- **Levels.** A lease is *read* (the holder caches what it reads; another
  process's write-open or truncation breaks it), *write* (the holder caches
  writes too; any other process's open breaks it), and may carry *handle*
  (the holder keeps the file open on a client's behalf; an unlink, a rename
  of the file or a rename over it breaks the handle part). A break names the
  level the conflicting operation leaves room for: a read-open breaks a write
  lease to read, a write-open or truncation breaks any lease to none, an
  unlink or rename strips handle.
- **Who may take one.** The holder of a description of a regular file the
  identity the descriptor acts as owns — the caller for its own open, the
  frozen identity for one conferred at spawn or opened beneath a delegated
  folder — so a lease delays only its owner's own files. A one-file grant
  holds none. A read lease needs the description open for reading and no
  other process's description open for writing; a write lease needs it open
  for writing and no other process's description open at all. The owner rule
  is judged only for a raise, under the volume's driver lock, so a holder
  whose file changed hands still lowers its lease. Leases count against
  `LimitKind::FileLocks` with lock records. No capability: the owner rule is
  the authority (§5.2 minimalism). A network volume holds none: its files
  change at its server, unseen.
- **The holder's own process never breaks its lease**, so a server holding
  several opens of one file for its clients arbitrates among them itself.
- **What is counted.** Every description of a regular file with read or write
  access, per node and per process, in the `Leases` of the volume
  registration that pinned it (`kernel/core/src/lease.rs`, one lock per
  registration): fresh opens, redeemed delegations, a demand-paged mapping as
  a reader for as long as it is mapped, and the kernel's own holds — a disk
  image attachment's file, an archive's work files — as `ProcessId::KERNEL`.
  An open counts itself before it checks for leases, so a raise sees it or it
  sees the raise. The kernel's security databases, replaced below the VFS by
  the kernel itself, are outside the contract: a lease on them needs the
  system user's identity, which no lease-taking service runs as.
- **The break.** A conflicting operation marks the lease breaking to the
  level it needs, readies the holder's `LeaseBreak` member, and parks (keyed
  per node, deadline-bounded, interruptible) until the holder has lowered the
  lease that far or released it, or the **35 seconds** — an SMB client's own
  break timeout — run out and the kernel lowers it itself, leaving the break
  pending as an acknowledgement owed, so the holder learns of every lowering
  and raises nothing before acknowledging. A second conflicting operation
  joins the pending break without moving its deadline. `OpenFlags::NONBLOCK`
  (and `UnlinkFlags::NONBLOCK`, `RenameFlags::NONBLOCK`) starts the break and
  fails `WouldBlock`, unless the break has run out, which the operation then
  lowers itself; an open with `TRUNCATE` truncates only once counted and
  clear. A name change's gate runs under the volume's driver lock, where a
  raise is judged too; the first break is waited out and a lease re-taken
  meanwhile is lowered at once, so a name change waits at most one break.
- **Surfaces.** `fs_lease(fd, level)` takes, lowers or releases a lease and
  acknowledges a break; `fs_lease_query(fd)` answers the held level and any
  pending break; `fs_lease_breaks` lists every descriptor of the caller's with
  a break pending. One `WaitSourceKind::LeaseBreak` member (`id` 0) stands for
  all of a process's leases, **edge-triggered** on the process's break
  generation, which moves when a break starts, asks for less, or is forced —
  so a server waiting on its own client for the answer is told once, not on
  every wait. `WaitSourceKind::LeaseRoom` (a descriptor naming the file, and
  the level another process's lease must come within) is level-ready once a
  refused operation has room, so a caller that will not wait learns when to
  ask again with no thread parked in the operation. A description's close
  releases its lease. Every take (`LEASE_TAKEN`) and every forced lowering
  (`LEASE_BREAK_FORCED`, naming the holder) is audited.

## 2. SMB leases (L2)

- **The protocol's bookkeeping is one table** (`lib/smb::server::leases`):
  per key the file it names, its state and epoch (v1 and v2 contexts, a v2
  epoch moving with every state change and break), the break under way — the
  target the client was told and the lower one asked since, sent once the
  first is acknowledged — and the 35-second acknowledgement bound, after which
  the lease drops to nothing. The memory share in the engine's tests and the
  file worker both keep their leases in it; it carries what the holder keeps
  beside each lease.
- **Granted only what a kernel lease holds.** The file worker anchors each
  key's lease on one of its opens' descriptions that can carry the level (read
  access for read and handle caching, write as well for write caching) and
  keeps that description open for the lease's life; a later open of the key
  that can carry more becomes the anchor. A grant is the strongest of RWH, RW,
  RH, R within what was asked, what the session's other opens of the file
  leave (none beside an open that writes, no write caching beside any), and
  what the kernel admits; the owner rule means a client caches only its
  account's own files. A folder holds none. A key binds one file: asking it
  for another is `STATUS_INVALID_PARAMETER`, checked before anything changes.
- **Arbitration.** The kernel arbitrates between processes — other sessions'
  workers among them; the worker arbitrates between its own keys by the same
  rules, breaking another key and parking the operation until its client
  answers. A kernel break is told to the client; its acknowledgement lowers
  the anchor; one the kernel lowered itself, or left unanswered, drops the
  lease.
- **Deferral.** Every open with data access, unlink and rename the worker makes
  is non-blocking; one a lease holds back parks on a `LeaseRoom` member for its
  file and its own bound, its request answered pending, while everything else
  goes on. Opens and their keys are let go cleanly when a parked open is
  cancelled or its tree closes.
- **Handle caching and sharing.** A sharing violation at admission makes the
  front ask every session holding the file open — across connections, relayed
  through their connections' inboxes — to break its handle caching, then judge
  the open once more (MS-FSA §2.1.5.1.2). A session ending answers what it
  owed.
- **Deliberate deviation.** Leases are per session, not per client GUID: each
  session's opens belong to its own process, so one client's two sessions on
  one file hold separate leases that break each other.

## 3. Change notification (L3)

- **The kernel says what arrived.** A watch's journal dates when each name
  last came into the folder, so a drain reports a name made, linked or
  renamed into the folder since that watcher last drained as *arrived*
  (`DirChange::Arrived`), apart from one changed in place and one gone.
- **The worker** arms `fs_watch` on a folder open at its first `CHANGE_NOTIFY`
  (authorised by the delegation, as `fs_readdir` is), joins it to its
  wait-set as a `DirWatch` member, and holds what changes between requests:
  *added*, *modified*, *removed*, filtered by the request's filter (name bits
  for added and removed, the in-place bits for modified). A subtree watch
  follows up to 256 folders, each armed before it is listed through a
  description of the worker's own; beyond that, or past 4096 held changes, a
  journal overflow, or a change it cannot see in detail, the next answer is
  `STATUS_NOTIFY_ENUM_DIR`. Closing the open answers a waiting request
  `STATUS_NOTIFY_CLEANUP`, cancelling it `STATUS_CANCELLED`, and the folder
  going `STATUS_DELETE_PENDING`. Storms are paced at 100 ms by the kernel.
