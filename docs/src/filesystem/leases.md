# Leases on open files

A **lease** lets the holder of an open file description cache what it read,
and what it means to write, and tells it — before anyone else is let in —
when that caching must stop. It is what lets the SMB server grant its
clients leases honestly: a local program opening a file a client caches
waits, bounded, until the server has broken the client's lease.

The syscalls are `fs_lease`, `fs_lease_query` and `fs_lease_breaks`; the
vocabulary is `lib/abi/src/lease.rs`; the manager is
`kernel/core/src/lease.rs`; the userland surface is `tairix_rt::fs_lease`,
`tairix_rt::fs_lease_query` and `tairix_rt::fs_lease_breaks`. The staged design
is `plans/LEASES.md`.

## Levels

| Level | The holder caches | Broken by another process's |
|---|---|---|
| `READ` | what it read | open for writing, truncation |
| `READ` + `WRITE` | writes too | open of any kind |
| `READ` + `HANDLE` (+ `WRITE`) | the open itself, past its close | unlink, rename of the file, rename over it — only the handle part |

Write and handle caching each ride on read caching; any other spelling is
`OutOfRange`. A break asks the holder to lower to the level the operation
leaves room for: a read-open takes write caching away, a write-open or a
truncation takes everything, a name change strips the handle.

## Who may take one

The holder of a description of a **regular file** the identity the
descriptor acts as **owns**: the caller for its own open, the frozen identity
for a descriptor conferred at spawn or opened beneath a delegated folder. A
lease delays only operations on its owner's own files, so no capability
expresses the authority better. A one-file grant is a bounded byte access,
not a role a lease serves, and holds none (`NotSupported`). The owner rule is
consulted only for a raise: a holder whose file changed hands may still lower
its lease and answer a break.

A read lease needs the description open for reading and no other process's
description open for writing; a write lease needs it open for writing and no
other process's description open at all. A process's own descriptions never
stand in the way of, and never break, its own lease — a server holding several
opens of one file for its clients arbitrates among them itself. An open that
may neither read nor write reaches no data and is not counted.

A volume whose files change where no kernel-counted open can see it — a
network filesystem, changed at its server — holds no lease (`NotSupported`).

## The break

The operation a lease is in the way of marks it breaking to the level it
needs, readies the holder's `LeaseBreak` wait-set member, and waits until the
holder lowers the lease that far or closes it. The wait is interruptible and
bounded by `LEASE_BREAK_NS` — **35 seconds**, an SMB client's own break
timeout. When it runs out, the kernel lowers the lease itself and audits it
(`LEASE_BREAK_FORCED`), leaving the break pending as an acknowledgement owed:
the holder learns of it as of any break, sees `breaking_to` equal to `held`,
and raises nothing until it has acknowledged with `fs_lease`.

* A second operation needing more room lowers the target of a break already
  pending without moving its deadline, so nothing waits past the first
  break's bound — and a break that has run out grants no fresh grace.
* An open with `OpenFlags::NONBLOCK`, an unlink with `UnlinkFlags::NONBLOCK`
  and a rename with `RenameFlags::NONBLOCK` start the break and fail
  `WouldBlock` at once, leaving nothing open, removed or moved — so a server
  that must keep answering its other clients never waits on one. Asked again
  once the break has run out, such an operation lowers the lease itself and
  goes ahead, as a waiting one would.
* An open with `OpenFlags::TRUNCATE` cuts the file only once it is counted
  and the leases it breaks are down.
* A name change asks each node it would remove or rename, under the volume's
  driver lock, whether a lease leaves room; a lease raise is judged under the
  same lock, so none slips between the check and the change. The first break
  is waited out in full; a lease taken again meanwhile is lowered at once, so
  no holder holds a name change off for longer than one break.
* A lease is never raised while one of its breaks is pending.

## What is counted

Every description of a regular file with read or write access is counted on
its node from its open to its release, per process, in the lease accounting of
the volume registration that pinned it — a delegation's redemption and a
kernel-held attachment (a disk image's file, an archive's work files) among
them, the latter as the kernel's own. A demand-paged mapping is counted as a
reader for as long as it is mapped, past its descriptor's close. Opens on
different volumes never contend for one lock, and while no lease is held
anywhere an open pays one relaxed load for the break test.

## Holding and observing

`fs_lease(fd, level)` takes, raises, lowers or releases the description's
lease and acknowledges a break; `fs_lease_query(fd, out, len)` writes a
`LeaseStatus`. One `LeaseBreak` member (`id` `0`) stands for all of a
process's leases. It is **edge-triggered** on the process's break generation,
which moves when a break of one of its leases starts, asks for less, or is
forced: a holder that answers its breaks only once its own client has — a file
server — is told once, rather than woken on every wait while the client
thinks, at the cost of one count per process, however many leases it holds.
`fs_lease_breaks(out, len)` then names every descriptor with a break pending,
each with its status. The description's close releases its lease and wakes
whatever it held up.

## Waiting for room

A caller refused `WouldBlock` learns when to ask again from a `LeaseRoom`
wait-set member: its `id` is a `LeaseRoom` — a descriptor of the caller's
naming the file, of any access, and the level another process's lease must
come within (read-handle for an open that reads, none for one that writes or
truncates, read-write for an unlink or rename). It is ready, level-triggered,
while every other process's lease on the file is within that level or past
its break's bound, and is woken whenever a breaking lease is lowered or
released. The caller bounds its own wait by `LEASE_BREAK_NS` from the refusal:
the operation asked again then lowers whatever is still in its way. No thread
is parked in the operation, and nothing polls.

Leases count against the `file-locks` resource limit together with advisory
lock records. Every take is audited (`LEASE_TAKEN`: process, level, node) and
so is every forced lowering (`LEASE_BREAK_FORCED`: holder, node, the process
that waited); a lease is no secret and names no principal it does not already
concern.

## Errors

| Errno | When |
|---|---|
| `NotFound` | `fd` is not open |
| `NotSupported` | a description no lease can be held through: not a regular file, a pipe, a one-file grant, a network volume |
| `PermissionDenied` | the identity the descriptor acts as does not own the file, or the description cannot carry the caching asked |
| `Busy` | another process's open stands in the way of the raise, or a break of the lease is pending |
| `LimitExceeded` | past the `file-locks` bound |
| `OutOfRange` | a level no lease can be |
