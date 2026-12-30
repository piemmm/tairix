# The capability lifecycle

How kernel class capabilities are granted, delegated, exercised, and
revoked across a real session. The staged build plan behind this page is
`plans/CAPABILITY_USE.md`; the per-task registry mechanics are
[Per-task capability registry](./captable.md).

## The layers

1. **Identity** — every process runs as a kernel-attested
   `(uid, gid, supplementary gids)` credential plus a capability record.
   The kernel supplies identity; a caller never does. `uid 0` carries no
   ambient power: powers come from capabilities, not from the uid.
2. **Class capabilities (`CAP_*`)** — the coarse "may use this subsystem
   at all" gates (`lib/abi/src/capability.rs`): `CAP_FS_ACCESS` admits a
   caller to the filesystem syscalls, `CAP_PROC_SPAWN` to `spawn`, and so
   on. They are checked before any state is touched — at dispatch, or as
   the handler's first act where *which* capability is required depends on
   the request's own content (`stream_write`'s console arm, `spawn`'s
   sandbox mode) — and confer no reach by themselves.
3. **Fine-grained authority** — the actual reach over any one object: the
   per-inode owner/mode/ACL/`required_cap` model for files, per-resource
   device grants for drivers, the per-fd descriptor table for streams. A
   `CAP_FS_ACCESS` holder is still refused any file the inode model
   denies.
4. **The intersection invariant** — a task's effective set is
   `user ceiling ∩ manifest request`, derived once by
   `TaskCapabilities::derive` at process admission and immutable for the
   life of the process. Neither side can widen the other.

## Where each ceiling comes from

- **System programs** (PID 1 `init` and every program the kernel launches
  before or outside an authenticated session) run as the system
  principal. There is no users-db row for it: the program's registered
  manifest *is* its ceiling, so the boot path passes the manifest as both
  derive bounds — the one legitimate manifest-as-ceiling shape.
- **User sessions** run under an authenticated account. The ceiling is
  the account's `capability_grants` field, stored in
  `/System/Security/Users` (`users-v1`, `lib/users`), verified and
  installed into the kernel `IdentityTable` at boot.
- **Driver processes** keep their own model: manifest-declared class
  capabilities plus per-node device-resource grants minted from the
  matched hardware-tree node.

## Delegation: spawn is the only transfer point

Authority is assigned exactly once, at process creation
(`KernelSpawnCtx::admit_process`); a running process can never change its
identity or grow its own set.

- **Inherit spawn** (no target uid): the child keeps the caller's
  credential **and the caller's stored user ceiling** — never the
  caller's narrower effective set. Its effective set is
  `child manifest ∩ that ceiling`, so a shell that launches `ps` hands it
  the account's ceiling and `ps` ends up with just what its own manifest
  requests within it. A **system-principal** caller
  (`TaskCapabilities::user_ceiling()` answers `None`) hands no account
  ceiling at all: a system program's inherit-spawned children are system
  programs too, each bounded by its *own* registered manifest, and the
  shape propagates to their own children.
- **Spawn-as-user** (`CAP_SPAWN_AS_USER` — held by PID 1 `init`, which
  switches every boot service and the login session onto its own
  compiled-in service account, and by `login`, which drops the
  authenticated session into the target user — `plans/USERS.md`): the
  kernel resolves the target account's full credential **and ceiling**
  from the `IdentityTable` (`LateIdentity::resolve_credential`) and
  derives `child manifest ∩ target ceiling`. The caller chooses *which*
  account; it fabricates nothing. The table's system half is installed
  by the boot `sec` phase (the compiled-in system identity), so the
  service switches work before any volume exists; human accounts
  resolve once the unlock publishes the merged table. With no table
  installed the switch fails closed with `NotImplemented`; an unknown
  uid is denied with `PermissionDenied`, never a guessed identity.

Both shapes ride on `SpawnCredential`: the ceiling is an immutable
kernel-side snapshot on the task record, never a caller-supplied value,
so delegation can only narrow. Every derivation emits the
`TaskCapabilitiesDerived` audit event carrying the derived count.

*Which* capability admits the spawn at all is decided by the attach block
and the path rather than at dispatch. A caller holding none of
`CAP_PROC_SPAWN`, the narrow `CAP_SANDBOX_SPAWN` or `CAP_SPAWN_AS_USER` is
refused before any work; then a canonical parser-sandbox block
(capability-empty child, no credential switch, no console inherit) is
admitted by `CAP_SANDBOX_SPAWN` or `CAP_PROC_SPAWN`, a spawn of the caller's
own attested program (`SPAWN_SELF`, not sandboxed) by `CAP_SPAWN_AS_USER` or
`CAP_PROC_SPAWN` — a service starting its own code in another role, as
another account, and nothing else, as the file server `smbd` does — and every
other spawn requires `CAP_PROC_SPAWN`. The narrow capability lets a principal decode untrusted
input in an isolated worker without also holding the authority to start a
general process — the graphical login screen holds it and nothing else
does, because `CAP_PROC_SPAWN` already subsumes it
([The parser sandbox](./sandbox.md)).

One **object-grained** delegation a holder mints explicitly is the
descriptor hand-off (`fd_grant`/`fd_redeem`, `plans/CAPABILITY_USE.md` CU6,
`plans/APPWIN.md` AW5, `plans/APPDATA.md` §3.8): a holder of `CAP_FS_ACCESS` — the desktop
session's trusted picker, or the app-data service handing over a blob —
delegates one of its **own** plain file descriptors or pipe ends, one-shot, to
a recipient named by the attested `ProcId` the grantor read from an `Origin`
— never by a task id, which is redrawn once its task is gone. For a file the
kernel captures the grantor's uid and effective set with the path and
re-authorises every operation on the delegated descriptor under *that*
identity; it records the recipient's instance with the delegation, and the
handle redeems exactly once through the unprivileged `fd_redeem`, for that
instance alone.

The delegation **attenuates and never widens**. It carries the grantor
descriptor's own read/write access and nothing more, with the open-time flags
dropped; a delegation handed on is the record its holder was given, never
re-captured, so a relay widens nothing (a pty end, resource or directory is
refused at mint); a writable delegation must
name a byte-extent ceiling, so an unbounded one cannot be minted at all; and
the audited grant dies unredeemed with its recipient. This is how an app with
**no** filesystem capability reads exactly the one file the user chose (the
`view.app` consumer), and how one reaches its own bulk data at full VFS
speed inside a store bounded by what the service granted — in both cases
without any new capability entering the vocabulary.

**A pipe end conveys itself.** Its delegation holds another reference to the
end, so one in flight holds its side open as a descriptor does, and one let go
unredeemed — with either process — is released as a close is: its peer wakes
to end-of-stream or `BrokenPipe`. A pipe's reads and writes check only the
descriptor's direction, so there is no identity to capture and no extent to
bound; the redeemed descriptor carries the grantor's direction and no more.
The gate is still `CAP_FS_ACCESS`, which the dispatcher checks before the
descriptor is read, and a grantor's pipe ends in flight are bounded by its own
`open-files` soft bound. A pty end is refused: its reads and job control answer
to the terminal's foreground, which a hand-off cannot carry.

**Spawn confers the same kind of authority, on a descriptor the parent already
holds.** A path-backed descriptor wired into a child's standard slot
(`FdWire`, `plans/SPAWN.md` SP10) reaches it as a delegation carrying the
*parent's* captured uid and effective set, because a path is re-resolved and
re-authorised under whoever holds it and the whole point of handing a child a
document is that the child need hold no filesystem capability. It differs from
a minted grant in what it bounds: a parent passes on the reach it has, so there
is no extent ceiling, where `fd_grant` attenuates deliberately. It is still
never a widening — the parent could perform every operation itself, a child
holding *more* than its parent is attenuated to the parent's set, and a
descriptor that is already a delegation passes through carrying its own
grantor's identity rather than being re-captured, so a spawn can never launder
authority its holder was never given.

**Where a descriptor points can be told without passing anything on.** A
holder that may not delegate — no `CAP_FS_ACCESS` — can still mint one live
instance a *location* of its own descriptor (`fd_grant_location`), which carries
the path and the user the descriptor reaches it as, and no access. The
recipient reads the path through `fd_redeem_location`, which needs
`CAP_FS_ACCESS` and refuses a reader of another user, so a path reaches only a
principal that could have named it, and nothing is opened. A location shares the
delegations' handles, bound and duplicate suppression; `fd_redeem` refuses one
and `fd_redeem_location` refuses a delegated descriptor. The redemption is audited,
as the disclosure. This is how an editor knowing its document by name only
has the desktop show the user where it lives
([session](../desktop/session.md#showing-where-a-document-lives)).

**A shared region is delegated by name too.** A holder of `CAP_SHM` passes on a
region only while it holds a grant for it itself: to the server of an endpoint
it may post to (`shm_grant`), to the caller whose call it is serving
(`shm_grant_peer`), or to a process it names by the attested `ProcId` read from
an `Origin` (`shm_grant_to`), resolved as the grant is minted, so an ended
process receives nothing. Each grant records the instance that delegated it,
and the recipient maps it only by naming that instance (`shm_map_from`), where
the terms it was granted on let it: a region may be granted for a device alone,
or to be passed on for one and nothing else, and nobody passes on more than it
holds ([syscalls](../architecture/syscalls.md)). A
recipient named outright never asked for what it holds, so one grantor keeps
at most `SHM_GRANT_TO_MAX` live regions with it; a region every holder has
released stops counting, and its grants are swept from the tables that hold
them. A driver that also holds `CAP_MEM_DMA` may lend such a region to its
device instead of mapping it (`dma_region_map`), naming the same grant and
instance: only a device a translation unit confines, in the context the driver
says. What a client delegates a driver it trusts to that driver, whose device
could copy it anywhere.

## Exercise, release, revoke

- **Exercise.** Every syscall/IPC dispatch checks the caller's effective
  set before touching state; fine-grained authority is then checked by
  the owning layer. Holding a class capability is necessary, never
  sufficient.
- **Release.** A process's set is released implicitly and atomically at
  process exit. A process may also narrow its own effective set at any time
  with `cap_delegate` naming itself (`tairix_rt::cap_narrow`), so a service
  drops what one phase needed before the next begins — `smbd`'s file worker
  keeps no capability before it serves a request, and a share opener keeps
  only what its one delegation needs. The kernel
  never widens a set. Sandboxed parsers get their narrow sets by being
  *spawned* narrow, which the manifest side of the intersection already
  expresses.
- **Revoke.** Editing an account's grant (or locking the account) takes
  effect at the **next spawn/login**; running processes keep the set they
  were derived with, exactly as POSIX processes keep their open fds. A
  compromised session that must die now is killed by an administrator,
  not live-revoked.

## The session baseline and the administrator

Every account that may start an interactive session is granted at least
`CAP_FS_ACCESS`, `CAP_PROC_SPAWN`, `CAP_CONSOLE_READ`,
`CAP_CONSOLE_WRITE`, `CAP_NET` (ordinary transport traffic through the
socket surface; the coarser `CAP_NET_ADMIN` and `CAP_NET_RAW` are not
baseline), `CAP_LOG_EMIT`, `CAP_JIT_MAP_EXEC`, `CAP_GPU`, and the
graphical-session class — `CAP_DISPLAY`, `CAP_INPUT_READ`, `CAP_SHM`, and
`CAP_DESKTOP_LAYER`, so a graphical login is an ordinary session, not an
administrative act; real reach stays per-inode, per-descriptor, and per-lease
(the kernel owner-gates every seat acquire, input drain, and present against
the live lease, and every shared-memory region against its owner).

`CAP_GPU` is the right to call a GPU's device channel ([`gpu-v1`](../abi/gpu.md)):
its driver binds the channel restricted-sender on it, so the kernel refuses a
caller without it at dispatch. It is baseline for the reason drawing a window
is: a context reaches only what it was given, is charged for what it makes,
and holds at most half the device's memory, so using the GPU is no more an
administrator's act than using the display.

`CAP_DESKTOP_LAYER` is presence on the desktop *outside a window of one's
own*: a small undecorated surface placed in screen coordinates, stacked
relative to other applications' windows, with the desktop-geometry and
pointer feeds that placement needs. Being undecorated is not the
privileged part — an app may already open an undecorated popup with no
capability, because a popup is anchored to a window it owns and is never
told its own screen position. This grants what that withholds.

It is baseline because a desktop companion is an ordinary thing for a
user to run, and because the ceiling is not what bounds it: the
intersection with a *signed* manifest is, so only a bundle whose manifest
asks for it can obtain one. It is a user-interface spoofing primitive, so
the containment is structural and lives in the desktop session: the
surface is capped below the narrowest surface the session draws for a
trusted decision (asserted at compile time against each of them), is
never in the focus rotation and is never routed a key, catches the
pointer only where its own content is opaque, sits below the icon bar at
its highest depth, and is hidden with both feeds stopped whenever a
trusted surface is up. Every open, refusal and retirement is on the audit
log, naming that the holder receives pointer position. See
`plans/CINDER.md`.

`CAP_JIT_MAP_EXEC` makes memory executable that no signed image carried:
`code_install` moves a page-aligned region a compiler sandbox wrote out of
its address space and maps it read-execute into another sandbox, at an
address the target's code window chooses (`plans/BROWSER.md` BR26). It is
baseline because an emulator or a browser with a just-in-time compiler is
an ordinary thing to run, and, as with `CAP_DESKTOP_LAYER`, the signed
manifest is what bounds it. The containment is structural: both processes
must be the caller's own capability-empty sandboxed children, and distinct;
a compiler's first install pairs it with that target for the compiler's
life, so a compromised compiler reaches only the sandbox it already serves;
the pages leave the compiler as they arrive in the target, every CPU's
instruction fetch made to see them first; and no mapping anywhere is
writable and executable at once. Its holder can therefore run generated
code neither in itself nor in any process that holds authority. Every
install is audited.

`CAP_LOG_EMIT` is baseline because a session legitimately reports its own
operational state, and a program built to log that structurally cannot is
a program that fails silently. It grants one bounded, kernel-validated
record on the **diagnostic** sink, attributed by the kernel — never by the
caller — to the calling task. It does **not** reach the hash-chained
security audit log, which stays kernel-only, so no program a user runs can
forge, alter, or truncate an audit entry. The cost is accepted
deliberately: any program a logged-in user runs may write to the
machine-wide diagnostic log, so log noise and provenance confusion are
possible, and on a debug build the captured serial line is user-writable.
A program still receives it only if its own manifest requests it,
intersected with the account ceiling.

An administrator is an account whose grant additionally includes the
administrative capabilities (`CAP_USER_ADMIN`, `CAP_FS_CHOWN` — the
`chown(2)` privilege to reassign a file's owner, `CAP_FS_MOUNT`,
`CAP_SYSTEM_POWER` — the authority to shut down or restart the machine,
`CAP_RLIMIT_RAISE`, `CAP_AUDIT_READ`, the global `CAP_SYSINFO_*` queries,
`CAP_TIME_SET`, `CAP_TIME_HIRES`, `CAP_MEM_PIN`, the
network-administration set `CAP_NET_ADMIN`, `CAP_NET_BIND_PRIVILEGED`, and
`CAP_NET_RAW` — running a privileged network service, or reaching below the
transport layer to run the diagnostic `ping`, is an administrative act, the
Unix `CAP_NET_BIND_SERVICE`/`CAP_NET_RAW` model — `CAP_NET_DISCOVER_ALL`,
browsing any link-local service type and enumerating every type, where an
application otherwise browses only the types its signed manifest declares
(`docs/src/userland/discoveryd.md`), `CAP_SETTINGS_WRITE`, changing the
machine's settings and reading its network addressing through the settings
service (`docs/src/userland/settingsd.md`), and `CAP_PROC_CONTROL`,
which `signal` consults only once its own-child and own-uid checks have
both come up empty: controlling a process that belongs to a *different*
principal is an administrative act, while signalling one's own children
or one's own other processes needs no capability at all) — no uid is special, there is no admin
flag, and group membership conveys file reach through ACLs, never class
capabilities. Driver-class and service-class capabilities
(`CAP_MEM_DMA`, `CAP_SPAWN_AS_USER`, `CAP_GPIO`, …) are never part of any
account ceiling: they belong to the specific system program whose manifest
requests them. `CAP_GPIO`, switching the lines a board's header lends, is
the cooling service's alone (`docs/src/userland/thermald.md`): a GPIO
controller's driver binds its header endpoint requiring it, so the kernel
refuses a call from anybody else.

Elevation is starting a new process under a more-privileged account
through the one `CAP_SPAWN_AS_USER` holder (login) after
re-authentication; there is no setuid and no "enter admin mode" for a
live process. The per-invocation form is the shell's
`elevate <user> <program> [argument ...]` builtin
(`plans/CAPABILITY_USE.md` CU5): it posts one synchronous IPC call to its
console's login supervisor over the reserved per-console rendezvous
(`lib/abi/src/elevate.rs`, derived from the caller's kernel-attested
`Origin::console`), the supervisor re-authenticates the offered
credentials with the same timing-equalised authenticator as the login
prompt and spawns the program as the target account with the request's
bounded argument vector, and the shell blocks until it exits. The vector
is what lets a caller run the tool that already owns a store with the one
change a user asked for rather than a second writer for that store
existing; it widens no authority, because the request already named an
arbitrary absolute program. The elevated child's set is
`its manifest ∩ the target account's ceiling`; the requesting shell's set
is untouched, refusal causes are audited but indistinguishable to the
requester, and the reserved rendezvous is bound only by the login service's
own account, holding `CAP_IPC_BIND_PRIVILEGED`, so a squatter can never
receive an elevation request ([reserved rendezvous](../architecture/ipc.md#reserved-rendezvous)).

The same rendezvous also answers a narrower, verify-only request
(`ElevateRequest::Verify`) that re-authenticates the **caller's own**
kernel-attested account and runs nothing — the primitive a graphical
session's screen lock uses to unlock itself, so no second authenticator
exists anywhere in the tree. It carries no username or uid on the wire:
the supervisor authenticates against the caller's `Origin::uid` (the same
`call_peer_origin` read the console placement check already uses), so a
caller can only ever re-verify itself. It is strictly weaker than a `Run`
request — it never spawns a program — and grants no authority a `Run`
request did not already carry.

A third form, `ElevateRequest::Launch`, is the run request with the reply
timing changed: the identical re-authentication, but it answers the started
program's **pid** and the broker never waits for it. A graphical caller
cannot use the blocking form — its reply arrives only once the elevated
program has exited, so a desktop session posting it would stop serving
windows to the very program it is waiting for, and the two would deadlock.
It grants nothing extra: same account, same re-authentication, same
`manifest ∩ ceiling` for the child, and its own audit records
(`LAUNCH_GRANTED` / `LAUNCH_REFUSED`, plus `LAUNCH_ENDED_ABNORMALLY` when
the child ends badly — its `stderr` is login's console, invisible behind a
desktop, so the reaper is the only observer that can say so). Because the
started program is login's child rather than the requester's, login tracks it in its own
launched-pid table — joined to the wait-set it already parks in — and reaps
it on the wake its exit produces; the requester never can, so no launch
leaves a zombie. The desktop's use of it is the clock menu's *Set Date &
Time…* row, which needs an account holding `CAP_TIME_SET` that a session
itself must never hold.

A fourth form, `ElevateRequest::LaunchWired`, is a launch whose program the
requester speaks to: the broker starts it over two pipes and hands the
requester its ends with `fd_grant`, replying the two delegation handles and
the program's kernel-attested instance. It starts the screen recorder alone,
for a recording whose sound the signed-in account may not record: the kernel
never widens a live process's set, so the recorder runs as an administrator
who allowed it, for that one recording, in the requester's own session —
whose seat the desktop's sound is checked against. It grants nothing a launch
does not: the same re-authentication and the same `manifest ∩ ceiling` for
the child, audited as `WIRED_GRANTED` / `WIRED_REFUSED`, and the child's every
end as `WIRED_ENDED`.

The two sets are policy with one definition: `lib/users` (the `grants`
module) defines `SESSION_BASELINE`, `ADMINISTRATIVE_SET`, and the
`administrator_ceiling()` union beside the account record that stores a
grant, and every author imports them — the image builder's debug `root`
account (`tools/mkimage`'s profile-keyed users-database seeding) and the
QEMU disk fixtures seed
exactly `administrator_ceiling()` (`plans/CAPABILITY_USE.md` CU3). The
baseline is a **ceiling**, never a program's manifest: the shell
requests its own exercised set (`SHELL_MANIFEST` — the console pair,
`CAP_FS_ACCESS`, `CAP_PROC_SPAWN`, plus the three `CAP_SYSINFO_*`
classes described below), the desktop session requests the
graphical class plus `CAP_PROC_SPAWN` (its taskbar launchers and
program-library popup), `CAP_FS_ACCESS` (its trusted file picker and the
catalog stores), and `CAP_LOG_EMIT` (its cache ledgers and the one-shot
record marking the desktop fully revealed — a framebuffer session's
`stderr` is the video console, so a diagnostic written there would paint
over the screen it describes), and every
program's manifest is sized to every gated syscall the program has
a code path to issue — **including capability-gated optional features
that degrade gracefully when the intersection strips them** — and to
nothing it has no code path for (`plans/CAPABILITY_USE.md` §4.5, CU7).
The manifest describes what the code *can* do; the account ceiling
describes what the user *may* do; the intersection does the security
work, so requesting an optional privileged feature is safe by
construction. `top` requests `CAP_SYSINFO_KERNEL` (the memory summary
line) and `CAP_SYSINFO_GLOBAL` (the `a` system-wide toggle), `ps`
requests `CAP_SYSINFO_GLOBAL` (`-e`/`-A`), and `sysinfo` requests the
three global observability capabilities its query surface exercises: an
administrator's intersection arms these features, while a baseline
account's strips them and each tool reports the refusal and continues
with its self-scoped core function.

The shell requests the same three for the two System Information API
reads it performs itself: the completion engine's resource-name lister,
and the *value-pipe* redirection that reads a value-backed reference on a
child's behalf (`cat < info:mem/physical` — `info:`/`state:`/`stats:` are
broker values, so no kernel descriptor opens on one and the reading
process has to hold the authority; `plans/ALIAS.md` §6.2). Widening the
shell rather than every reader tool is the deliberate trade: one
long-lived process gains the request instead of ten short-lived bundles,
and it gains no *reach* — holding `CAP_PROC_SPAWN` already let the shell
read any of these facts out of a spawned `sysinfo`, so the change makes
the read direct and attributable rather than laundered through a child.
Both features degrade the usual way: a selector domain is silently
skipped, and a value redirection is refused naming the capability it
needed, while the whole baseline REPL keeps working. Each list is one shared definition
per program in the kernel's `program_manifests` module, pinned by an
exact-set unit test, with the above-baseline subset of every session
tool additionally pinned as its own audited, reviewed set (CU2, CU7).
The whole lifecycle is proven end to end by the
`tairix-test-session-ceiling-qemu-aarch64` QEMU vertical: unlock, root
login, `cd`/`pwd`/`ps` under the seeded ceiling, and a `ulimit`
hard-bound raise refused because the shell's manifest does not request
`CAP_RLIMIT_RAISE` even though the account ceiling carries it.

## User management (`users_admin`, CU4)

A running system edits its accounts through one `CAP_USER_ADMIN`-gated,
audited syscall, `users_admin` (`lib/abi::users_admin`): a versioned,
typed request per operation — create/modify/delete an account,
lock/unlock, replace its grant ceiling or stored password record, turn its
SMB sign-in on or off, create/delete a group, or list either database's
non-secret fields.
There is no raw-text edit path: the databases' salted password records
never leave the kernel (`CAP_USERS_READ` stays login's alone), and every
decision is audited per operation (`USER_ADMIN_APPLIED` /
`USER_ADMIN_REJECTED`, ids 4045/4046) with the caller's kernel-attested
uid.

The kernel engine (`kernel/core::useradmin::UserAdminEngine`) applies
each operation whole-or-not-at-all through one commit path:

- **Delegation narrows.** A grant edit may add only capabilities the
  *caller's own* effective set holds — an administrator cannot mint an
  account more powerful than themselves.
- **User management cannot be bricked.** The last active account holding
  `CAP_USER_ADMIN` can be neither deleted, locked, nor stripped of that
  grant.
- **The boot checks re-run.** Every candidate state passes the same
  `lib/users` validation and identity-table verification the boot load
  runs (group referential integrity included), and the serialised texts
  are bounded by the on-disk format maxima the next boot's parser
  enforces.
- **Disk first, then live.** What an operation changes is persisted
  crash-safely to `/System/Security` (each file written whole to a temp
  node carrying the record `lib/users`' `SecurityFile` defines for it, then
  renamed over the original) through the root volume's one writable
  driver, and only then are the live users-database text, identity table
  and SMB sign-in verifier swapped — so a change binds at the **next**
  spawn, login or sign-in while running processes keep the sets they were
  derived with (the revoke model above). Creating an account also
  provisions its `/Users/<name>` home, owned by the new account,
  owner-only.
- **The NT-hash store never outruns the accounts.** A password set, a lock
  and a deletion return the account's SMB sign-in to waiting or off, and
  that commit writes `/System/Security/Ntlm` before the account database,
  so no crash leaves an old password's hash beside a new password. Turning
  sign-in on is refused unless the account is active and the root volume is
  encrypted (`plans/SHARING.md` §2).

`CAP_SMB_SERVE` is the right to have the kernel verify an NTLMv2 sign-in
against the NT-hash store (`ntlm_verify`). It guards that whole class of
verification — an oracle over password-equivalents, metered per account —
and is held by the SMB file server's account alone.

The first holder is the interactive `users` tool
(`userland/shell/users`, `/System/Commands/users.app/Run`), whose manifest
requests the console pair plus `CAP_USER_ADMIN` — deliberately above the session
baseline, so the intersection arms it only for an administrator account
and leaves it inert for everyone else. Passwords are hashed client-side
into salted PBKDF2 records (salt from the kernel CSPRNG via
`sys:random`), so no plaintext crosses the syscall boundary.
