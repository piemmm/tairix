# FILELOCK — advisory byte-range file locking

Status: **done**. The mechanism, its userland library surface, and the
`flock` command app are live. The reference page is
`docs/src/filesystem/locking.md`; this file records the decisions a future
contributor must not re-litigate, and what is deliberately out of scope.

## Decisions

1. **One model: byte-range advisory locks owned by the open file
   description.** What Linux calls an OFD lock (`F_OFD_SETLK`). There is no
   second lock space: a whole-file lock is the range `[0, ∞)`, so this
   subsumes `flock(2)`, and POSIX record locks are **not** offered at all.
   Their owner is the process, so closing any descriptor for the file drops
   them and two threads sharing a file cannot use them — the footguns OFD
   locks were invented to remove. Do not add them back for familiarity.

2. **Advisory, never mandatory.** A lock coordinates participants who opt
   in; the access-control boundary stays the per-inode
   owner/mode/ACL/capability model. Mandatory locking would hand any
   principal with write permission a way to stall every other reader of a
   file indefinitely — authority the file's permissions never granted — and
   its write-time check is racy. Linux deleted its implementation in 5.15.
   An "opt-in enforced mode" was considered and rejected for the same
   reason. If a future request asks for enforcement, it is a design
   conversation, not a patch.

3. **Acquisition is checked even though the lock grants nothing.**
   `CAP_FS_ACCESS` at the dispatcher; the node the descriptor pinned
   re-authorised under the descriptor's authority on every call; a shared
   lock needs read access and an exclusive one write access; the
   per-process record count bounded by `LimitKind::FileLocks`, which the
   process's leases (`plans/LEASES.md`) count against too. A
   descriptor of the opener's own or one conferred at spawn is a lock
   subject; a grant is not.

4. **Keyed on the pinned node, not on a path or a number.** The key is the
   volume registration and the id its driver holds the node under
   (`plans/OPENFILE.md`), so a rename moves nothing, a FAT write keeps the
   key, and no request asks the node for its identity.

5. **Fairness is designed in, with two exemptions.** A request prepared to
   wait conflicts with earlier-queued waiters as well as holders, so a
   stream of readers cannot starve a writer. Exempt: a non-blocking request
   (it cannot starve anyone by waiting) and a conversion of a range the
   owner already holds (queueing it behind a newcomer could only deadlock
   it). Removing either exemption reintroduces a deadlock the tests pin.

6. **Deadlock detection is sound, not complete, and that is the design.**
   The wait-for graph is over descriptions, walked breadth-first with an
   explicit worklist (never recursion — a hostile process would choose the
   depth). It catches every cycle whose participants block and hold through
   the same description, which is what a program that locks the file it has
   open does, and every self-deadlock. It does not catch a cycle whose
   participants block through one description while holding through
   another; that wait ends when a participant closes or exits and stays
   interruptible throughout, so it is recoverable rather than an unkillable
   hang. Linux detects none of these cases for OFD locks. Closing the
   remaining case exactly needs an AND-OR fixpoint over
   description→process→task reachability, which would couple the lock
   registry to the address-space registry and the thread table; that
   coupling is the reason it was not done, not an oversight. A waiter's
   edges are exactly the conflicts acquisition decides — the holders in its
   way and the waiters queued ahead of it, holders alone for a conversion —
   so waiters queued behind one holder are an ordinary wait.

7. **Release is the kernel's job.** The owner identity lives on the open
   file description (`kernel/core/src/aspace.rs`, `Description`), whose
   `Drop` releases the locks. Close, exit, kill and fault all go through
   it, so there is no stale-lock problem and no unlock a program can forget.

8. **Two projections, not a coverage partition.** Conflict detection reads
   an ordered map of the file's exclusive records (non-overlapping by the
   meaning of exclusivity, so an exact `O(log n)` interval index) plus a
   count of the shared ones. A full coverage partition carrying per-run
   owner sets was considered: it would make the exclusive-versus-many-
   shared-owners case `O(log n)` too, at the cost of a second accumulating
   invariant that can drift from the records it describes. The two
   projections change with each record an operation adds or removes, in the
   same step, so an operation costs what it touches rather than what the
   file holds; the two randomised runs rebuild them from the records after
   every step and compare (`invariants_hold`), and that rebuild-and-compare
   is what the incremental form rests on — never drop it.

9. **Memory is taken before anything changes.** An acquisition, a queueing
   and an unlock that cuts a record take every allocation they need first,
   and one the heap cannot hold is refused `OutOfMemory` with the registry
   as it was. An unlock of whole records and a description's release need
   none — a caller can always let go — and a release that cannot list whom
   it frees wakes every waiter on the file, or, closing a description with
   no room even for that list, every lock waiter; each re-tests its own
   request.

## Shape

| Piece | Path |
|---|---|
| ABI vocabulary | `lib/abi/src/filelock.rs` (`LockMode`, `LockFlags`, `LockRange`, `LockConflict`) |
| Syscalls | `FS_LOCK` (120), `FS_LOCK_QUERY` (121) in `lib/abi/src/syscall.rs` + `syscalls.rs` |
| Manager | `kernel/core/src/filelock.rs`, tests in `filelock_tests.rs` |
| Owner identity | `Description` in `kernel/core/src/aspace.rs` |
| Wait queue | `FILE_LOCK_WAITQ` + `file_lock_wake` in `kernel/core/src/waitq.rs` |
| Handlers | `fs_lock` / `fs_lock_query` in `kernel/core/src/syscalls.rs` |
| Resource limit | `LimitKind::FileLocks`, default `default_file_lock_records` in `kernel/core/src/rlimit.rs`; lock records and leases share it |
| Userland library | `tairix_rt::File::{lock, try_lock, lock_timeout, unlock, lock_conflict}` |
| Command app | `userland/apps/flock` |
| Reference | `docs/src/filesystem/locking.md` |

`deadline_for` moved from `kernel/core/src/futex.rs` to
`kernel/core/src/waitq.rs` when the lock wait became its second consumer:
it is the one definition every timed park site reads.

## Remaining

* **A QEMU vertical.** The manager, the handlers and the descriptor
  lifecycle are host-tested, including two randomised runs against a
  per-byte model and a per-owner exclusion model. What no host test shows
  is the whole path on a running kernel: two hardware-isolated user tasks
  contending, one parking on `FILE_LOCK_WAITQ` and being woken by the
  other's release, and a task's locks releasing when it exits rather than
  unlocking. The user chassis (`tests/integration/user_chassis`) is the
  template: each contender a process spawned through the production spawn,
  in an address space of its own.
* **`vim`'s consumer.** `plans/VIM.md` V6 names advisory locking as a
  prerequisite for its swap-file and file-change detection work. The seam
  it wanted now exists.
