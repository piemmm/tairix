# Seat ownership

A **seat** is one physical display plus the keyboard and pointer attached to
it. Seat ownership decides which task owns that surface, how the ownership is
granted, released, and forcibly revoked, and where the seat's input is routed
at every moment. The staged design lives in `plans/DISPLAY.md`; this page
describes what is implemented.

## The model (`lib/seat`)

`tairix_seat` is the arch-neutral, dependency-free, `no_std` state machine
behind seat ownership — the single definition the in-kernel seat registry and
the user-space seat manager both build on (Stages D2–D6 of
`plans/DISPLAY.md`).

One seat is a `SeatState`: a **lease**, whom the seat is **given** to, and a
**foreground text console**.

- **Give** (`SeatState::give`): the administrator path that decides who may
  acquire the seat — one process alone, every process of one login session, or
  nobody, which is how a seat starts (`Grantee`). Each is named by a process
  instance, which is never reused, so what was given to a process that has ended
  is nobody's rather than the next one's. A lease already held stands until it
  ends.
- **Acquire** (`SeatState::acquire`): grants the seat to the kernel-attested
  caller (`Claimant` — its process, its instance and its login session, never a
  caller-supplied claim) and mints a `Lease`. A seat not given to the claimant
  refuses it with `NotGiven`, held or not; one held by another task refuses
  with `SeatBusy` — ownership is never displaced — and a double acquire by
  the holder is surfaced as `AlreadyOwner` rather than silently succeeding.
- **Standing** (`SeatState::standing`): what the seat is to a claimant — the
  lease it holds, or that it holds none and the seat is given to it. A program
  waiting for its screen is told apart from every other by it before it has taken
  anything.
- **Release** (`SeatState::release`): only the recorded owner may release;
  anyone else is refused with `NotOwner`. This is what makes "an ordinary
  task cannot steal focus" an enforced invariant rather than a documentation
  claim.
- **Revoke** (`SeatState::revoke`): the administrator path (the
  `CAP_SEAT_ADMIN` authority, Stage D3) evicts the current owner,
  returning the evicted identity for the audit log. Revocation is
  **observable**: the evicted task's next owner-gated call is refused with
  the distinct `SeatRevoked`, so a well-behaved compositor learns it lost the
  seat instead of scribbling over the new foreground. A fresh acquire —
  including an explicit reacquire by the evicted task, where the seat is still
  given to it — clears the marker: an acquire is a new, capability-checked
  claim.
- **Lease generations**: every grant carries a per-seat monotonic
  generation, so a lease that survived a revoke/reacquire cycle can never be
  confused with the live one. Stage D4 derives the framebuffer present right
  from this live lease.
- **Routing** (`SeatState::route`): a held seat's key edges go to the owner's
  desktop channel; an unowned seat's — including immediately after a revoke —
  go to the seat's foreground text console, never to a stale desktop channel.
- **Owner-gated access** (`SeatState::access`): the check a present or
  desktop-keyboard-drain path applies against the live lease.

Every transition is total and fail-closed: an illegal request returns a typed
`SeatError` and leaves the seat unchanged; no path panics. The type is a pure
value — capability checks happen in the kernel before its methods are
reached, and the registry hosting it owns the synchronisation.

## What the kernel enforces (Stage D2)

The kernel hosts this state machine in its seat registry
(`tairix_kernel_core::seat::SeatRegistry`): every seat on the machine,
each holding its own `SeatState` under its own lock next to the input
sinks it routes between — the seat's foreground text console type-ahead
queue and its bounded desktop keyboard, pointer and touch channels, and the
one `lib/input` `KeyboardState` every keyboard on the seat is read through, so
the keyboards share their modifiers, locks and layout. The three desktop
channels are bounded rings (64 key records; 256 pointer records — a pointing
device emits far more events between per-frame drains; 64 touch frames, half
a second of a touchpad scanning at 125 Hz) and all zero each record as it is
drained, so a typed secret never lingers. A full channel never displaces what
it holds: the keyboard and pointer channels keep a slot for the release of
every press they queued and refuse a press they could not also take the
release of, so no key or button the desktop saw go down stays down, and they
refuse the release of any press they did not take, so none is seen to come up
that was not seen to go down; the pointer channel folds new motion and scrolling into its
newest record of the same kind, so no displacement is lost; and the touch
channel drops its oldest frame, which the next supersedes. The three reads
are one path (`SeatRegistry::read_with` for an `InputKind`), and a record
leaves its channel only by reaching its reader: one whose copy into the
reader's buffer fails stays first while the lease it was taken under is still
live, so a keystroke is never lost to a buffer the kernel could not write, and
an ended lease's records are never handed to the next one. Every seat-addressed
syscall names its seat and fails closed with `Errno::NotFound` for one
that does not (or no longer) exist.

- `display_acquire` (`abi-v1` 23, `CAP_DISPLAY`) records the
  kernel-attested calling task as the named seat's owner and returns the
  minted lease's generation (`>= 1`) — the client-visible handle the
  present right is derived from (Stage D4 below). A seat the caller is not
  given refuses the claim with `Errno::PermissionDenied` (Stage D14 below), one
  held by another task with `Errno::SeatBusy`; a repeat acquire by the
  holder is surfaced as `Errno::AlreadyExists`. While a process holds any
  seat's display, every thread of it runs in the scheduler's `High` band, so
  the session the user is looking at keeps its frames however busy the
  applications under it are; a release, a revocation or an unplugged display
  drops it back to the level its principal set (`sched_set_priority`).
- `display_release` (`abi-v1` 24, `CAP_DISPLAY`) is owner-checked: a
  caller that does not hold the seat is refused with
  `Errno::SeatNotOwner` (`Errno::SeatRevoked` once, after an
  administrative eviction) and the owner keeps the seat.
- `keyboard_read` (`abi-v1` 25, `CAP_INPUT_READ`) is owner-gated through
  `SeatState::access`: only the seat's owner drains its desktop keyboard
  channel, so a second capability holder — even the owner of *another*
  seat — can never siphon this session's keystrokes.
- `key_inject` (`CAP_INPUT_INJECT`) carries a `KeyEdge` — which physical key
  went down or up — and the seat whose keyboard produced it (the boot seat
  for a directly attached keyboard). The seat reads it into a `KeyInput`
  record through its keyboard state, consuming a press of a key already down
  and a release of one not down unread, and routing follows that seat's
  `SeatState::route`: a held seat's records go to its owner's desktop
  channel, an unowned seat's presses are typed into its foreground text
  console — a released seat returns the keyboard to the text login
  immediately.
- `pointer_inject` (`abi-v1` 78, `CAP_INPUT_INJECT`) and `pointer_read`
  (`abi-v1` 79, `CAP_INPUT_READ`) are the pointer analogues: a
  pointer-input driver injects each decoded relative motion or resolved
  button edge for its device's seat (a `PointerInput` record is
  screen-independent — the seat owner, which owns the compositor,
  accumulates displacements into the on-screen position; a scroll wheel
  rides the same channel as a `Scrolled` record in scroll units), the registry
  queues it on a held seat's pointer channel with when it happened (the time
  its driver stated, else its arrival), and only the live lease owner drains
  it, through the same `SeatState::access` gate as `keyboard_read`, so no
  other capability holder can observe the pointer stream. Each record is
  drained with its time (`TimedPointer`), so the desktop times a click by its
  device and not by its drain. While the seat is unowned the record is consumed and
  discarded: the text console has no pointer consumer, and the driver
  never learns — and never chooses — the destination.

  A button edge additionally passes the seat's **chatter filter** before the
  lease is consulted. A worn switch can emit a second press a few milliseconds
  after its release that the device meant as one click; a press inside
  `input.mouse.debounce` of the same button's last release is dropped, and the
  release that closes that pulse is dropped with it, so no consumer is left
  holding half an edge pair as a latched grab. The default window is 25 ms —
  above the few milliseconds a switch chatters for, below the 60–100 ms of a
  deliberate double-click — and **`0` disables the filter**, which is what a
  device whose rapid-fire mode emits deliberate click pairs at ~10 ms needs.
  Motion and scroll are never filtered. The window is measured between the
  times the *device* reported the two edges, as the driver states them with
  each record, never between their injections: a driver catching up after a
  stall injects distinct clicks back to back, and judging those would drop the
  second. An edge stated with no time (`POINTER_EDGE_UNTIMED` — the virtio
  driver's, whose virtqueue carries none and whose buttons do not bounce), and a
  release and press stated at one instant (two reports read together), are
  never judged. The history is one device's: a button edge from another
  injecting process starts it afresh, so one device's release never judges
  another's press. It is applied here, at the one funnel every injector passes
  through, rather than per driver: the filter would otherwise be duplicated in
  each, and a driver holds no configuration authority to read the operator's
  window with. The per-button history (`ClickDebounce`) is the seat's; the
  window and the times are supplied to it, so it reads neither behind the
  caller's back. The first
  delivered record of each input kind emits that kind's one-shot
  `INPUT_DELIVERED` witness (`kind=key` / `kind=pointer` / `kind=touch`), so
  keyboard, pointer and touch liveness are separately attributable from the
  log.
- `touch_inject` (`abi-v1` 134, `CAP_INPUT_INJECT`) and `touch_read`
  (`abi-v1` 135, `CAP_INPUT_READ`) carry touch frames — every contact on one
  surface in one scan ([Input events](../abi/input.md)) — gated and routed as
  the pointer pair is. The kernel stamps each frame with its injector and its
  arrival over whatever the driver wrote, so the owner's gesture recogniser
  ([`tairix-touch`](../lib/touch.md)) follows each surface by its true source
  and times a tap by arrival rather than by when a busy desktop read it.
  Desktop input is deliberately *not* a named IPC port: a port's receive
  gate is capability-only and cannot express "only the live seat-lease
  holder may drain".

Both `display_*` calls are audited per call (a seat hand-over is the
analogue of a foreground-tty switch), and every refusal is a typed
`Errno`, mapped from `SeatError` in exactly one place
(`tairix_kernel_core::seat::seat_errno`).

## Seat administration (Stage D3)

The seat-multiplexing authority — the `chvt`/`logind` analogue — is one
capability, **`CAP_SEAT_ADMIN`** (id 33), enforced by audited syscalls and
held by two services: the seat manager, which carries out other programs'
administrative requests, and the login service, which says who may take the
screen (Stage D14 below).

- `seat_switch` (`abi-v1` 70, `CAP_SEAT_ADMIN`) retargets which installed
  text console an unowned seat's input drains to. The seat id and the
  console index are validated against the live
  topology **before** any state changes — an unknown either fails closed
  with `Errno::NotFound`, so a typo can never strand input on a console
  that does not exist. A held seat keeps routing to its owner until the
  lease ends. Every switch is audited (`SEAT_SWITCHED`, event 4051, with
  the seat and the new foreground).
- `seat_revoke` (`abi-v1` 71, `CAP_SEAT_ADMIN`) forcibly evicts the
  current lease holder through `SeatState::revoke`. An unknown seat fails
  closed with `Errno::NotFound`; an unowned seat refuses with
  `Errno::SeatNotOwner` (there is no lease to revoke). On success the seat
  is immediately acquirable, input returns to the text foreground, and the
  evicted owner's next owner-gated call fails closed with the distinct
  `Errno::SeatRevoked`. Every eviction is audited (`SEAT_LEASE_REVOKED`,
  event 4052) **with the evicted owner's task id**, so every eviction is
  attributable.
- **`seatmgr`** (`userland/system/seatmgr`, installed at
  `/System/Services/seatmgr.app/Run`, launched by PID 1) binds the reserved
  `SEATMGR_ENDPOINT` rendezvous (`tairix_abi::seat`, squat-protected by
  the `CAP_IPC_BIND_PRIVILEGED` gate) and serves the typed
  `SeatAdminRequest` operations, requiring each *requester's*
  kernel-attested origin to itself carry `CAP_SEAT_ADMIN` before the
  syscall is issued — the broker adds audited policy without laundering
  its own authority onto an unprivileged caller, and the kernel re-checks
  the capability and every index on each call. Headless-safe: nothing in
  it depends on a graphical session.

## Who may take the screen (Stage D14)

Every account's desktop holds `CAP_DISPLAY`, and so may any program the account
runs, so the capability alone cannot say whose turn the screen is: between a
login screen's end and the next desktop, or a desktop's end and the next login
screen, whoever acquired first would have it, and could put a login screen of its
own before the next person at the machine. So a seat is **given** to one party at
a time, and `display_acquire` admits no other:

- `seat_give` (`abi-v1` 193, `CAP_SEAT_ADMIN`) gives a seat to one live child of
  the caller's — that process alone, and nothing it starts — or, for `0`, to
  nobody. The child is bound to its instance while the kernel checks it is the
  caller's.
- `SPAWN_FLAG_SEAT`, on a spawn that founds a login session, gives the seat to
  every process of that session. The gift is made under the lock that admits the
  child's record, before the child can run, so nothing the session starts is
  refused its own screen for being early; it needs `CAP_SEAT_ADMIN` too, and a
  child that is never admitted moves no seat.
- Every seat starts given to nobody, a hotplugged one included, and each gift
  replaces the last. A lease already held stands until it ends: whoever is leaving
  finishes, and one that will not leave is put off with `seat_revoke`.
- Whoever a seat is given to may ask what its display runs (`Query`) while the last
  holder still has it, and may do nothing else there until it takes the seat. It
  could take the seat and ask, so it learns nothing it may not; told early, it has
  its first frame ready when its turn comes.

Each gift is audited (`SEAT_GIVEN`, event 4058, with the seat, whether it went to
a `process`, a `session` or `nobody`, and the task). A refused acquire is recorded
by the dispatcher with the caller's attested identity, as every refused audited
call is.

The [login service](../userland/login.md#who-has-the-screen) is what gives the
boot seat: to each login screen, desktop and text login as it starts it, to a
session it brings back, and to nobody once a desktop has stepped aside.

## The present right follows the live lease (Stage D4)

Mapping the framebuffer (`CAP_MMIO_MAP`) and owning the seat
(`CAP_DISPLAY`) are separate facts; Stage D4 couples them at the display
driver's present path, so "I can write pixels" no longer implies "I own
the screen":

- The `lib/abi` seat handle is `tairix_abi::seat::SeatLease` — seat id,
  owning process, and the mint-time generation `display_acquire` returned.
  A lease is the acquiring thread's process's: any of its threads presents
  and drains through it, and the process teardown releases it.
  The generation is what makes a stale pre-revoke handle refusable even
  after its owner reacquires the seat: `tairix_seat::SeatState::verify`
  (the one definition of the check) accepts exactly the live
  owner-and-generation pair.
- The check reaches a display driver through its host:
  `DriverHost::seat_gate()` returns the `SeatGate` the kernel bound to
  the presenting client's lease (`SeatRegistry::present_gate`), and every
  driver (`framebuffer`, `vesa`, `gpu_virtio`, `bcm2711_hvs`) consults it
  **first**, before
  any validation or surface access. The gate re-reads the registry's
  live lease on every call; it caches nothing.
- A revoked client's present is refused with the distinct
  `DriverError::SeatRevoked` (mapping to `Errno::SeatRevoked`), so a
  well-behaved compositor learns it lost the seat; any other dead handle
  (unowned seat, another owner, stale generation, foreign seat id) is a
  plain `DriverError::PermissionDenied`. Either way the refused frame
  never touches the scan-out surface, even though the client's
  framebuffer mapping still exists.
- A host with no seat wired — a headless build or a boot-console
  bring-up surface — exposes no gate, and the driver presents ungated:
  there is no lease to derive the right from.

The aarch64 framebuffer QEMU vertical proves the property end to end on
a real kernel seat registry: the owner presents, an administrative
revoke evicts it, the evicted client's next present is refused (its last
frame stays on scan-out), and the new foreground's fresh lease renders.

## Multi-seat and hotplug (Stage D6)

A machine with several displays is several **independent seats**, one
uniform kernel object each — its own owner, lease generations, foreground
console, input routing, and present gate — all reusing the one `lib/seat`
state machine:

- **The boot seat (id 0, `SEAT_PRIMARY`) always exists**, even headless,
  where it is a text-only seat; its text sink is the console that owns
  the directly attached keyboard. Every further seat is minted by
  hardware discovery.
- **Hotplug rides the one discovery path.** A display-class node
  published into the live hardware tree (`hw_emit_node`) mints a seat
  for it, and the node's removal (`hw_remove_node`, including as a
  removed subtree descendant) destroys it — no reboot, no parallel
  device list. Both topology changes are audited with the seat and node
  ids (`SEAT_CREATED` 4053, `SEAT_DESTROYED` 4054). The seat and its
  room in the registry are reserved before the node is published, so a
  heap refusal fails the publish with `OutOfMemory` and nothing is
  published, and attaching the reserved seat cannot fail. The seat is
  built straight into its allocation: its input rings run to kilobytes,
  too many to stage on a kernel stack.
- **Seat ids are minted monotonically and never reused**, so a stale
  lease, handle, or record can never alias a later seat — even the same
  display replugged mints a fresh id.
- **A destroyed seat fails closed everywhere, instantly.** Every call
  naming the dead seat — acquire, release, inject, drain, switch, revoke
  — refuses with `Errno::NotFound`, and a still-held lease's present
  gate refuses the very next frame (the gate re-resolves the seat on
  every call). The dead seat's keyboard channel is zeroed as it is
  freed, so an undrained keystroke never outlives its seat.
- **Independence is enforced, not assumed.** One seat's acquire, revoke,
  or input never touches another's; each seat's channel is drained only
  by its own owner (cross-seat drains are `SeatNotOwner`).

The QEMU vertical's multi-seat phase proves two seats with independent
owners and input routing on a real registry, presents under the hotplug
seat's lease, then detaches the display and shows the dead seat's lease
refused while the boot seat is untouched; kernel host tests drive the
same lifecycle through the real `hw_emit_node`/`hw_remove_node`
handlers.

## Per-console controlling owner (Stage D5)

Text consoles get the controlling-terminal arbitration POSIX job control builds from
session leaders, foreground process groups, and `SIGTTIN`/`SIGTTOU` — but
as a kernel-tracked fact with fail-closed refusals instead of racy
asynchronous signals.

- **The controlling owner is a kernel-tracked task id per console.** While
  an owner is recorded, **only the owner** drains that console's input
  queue (`stream_read`) or changes its line discipline
  (`stream_input_mode`); every other task — including the granting shell
  itself — is refused with the typed `Errno::NotForeground` (27) *before
  any input is consumed*, a parked reader included: the gate is asked again
  before every byte it takes, and a change of hands wakes it to ask. Two
  tasks on one console can never both drain it. An unowned console reads
  openly (single-tenant bring-up).
- **A process may hold its own terminal.** `console_foreground` with the
  caller's own pid makes it the owner and its own granter — the shell's
  standing at its prompt, from start-up and again after every foreground job,
  so a background job reads nothing until it is brought forward.
- **Handoff is an explicit, checked call, and moves only down the spawn
  chain.** `console_foreground` (72, `CAP_CONSOLE_READ`) grants the
  ownership to a **live child of the caller** (the same
  `ProcessWait::authorise_child` bookkeeping `wait`/`signal` use —
  inherited and intersected, never widened) and records the caller as the
  **granter**. The slot transition itself is owner-checked on the console
  device: a grant is honoured only from an unowned console, the recorded
  granter (re-targeting between its own children), or the current owner
  (delegating onward to its own child); a release (`pid = 0`) only from
  the granter or the owner. A bystander can neither take the drain right
  nor open the console by clearing the slot — both are refused with
  `NotForeground`. A spawn can make the same grant to the child it admits
  (`SPAWN_FLAG_FOREGROUND`), before the child can run, which is how the
  shell starts each foreground job.
- **Parties are instances, not numbers.** Owner, granter and caller are each
  named by process and instance, so a process that draws a dead party's
  number can neither read as the owner nor act as one.
- **No wedged consoles.** A vanished owner never strands its console: the
  `exit` path releases any console ownership the exiting task held, and
  the read gate clears a recorded owner whose number no longer names its
  instance — it can heal, never widen.
- **Signal routing rides the same slot.** The cooked-mode `^C`/`^Z`
  delivery to the foreground job (SP9) targets the same recorded owner when
  it is a **job** — a process the terminal was handed to — so "who gets the
  interrupt" and "who drains the input" can never diverge; a process holding
  its own terminal is no job and reads those bytes. The
  slot records the owner's process *instance* beside its pid, and the
  delivery refuses a target whose pid now names a different one — an id whose
  task is gone may be drawn again, and a mis-delivered `^C` would kill a
  bystander.

- **Where it stands, and when it moves.** `foreground_held` (139) answers
  whether the caller owns the terminal, and a `Foreground` wait-set member
  is an edge on the terminal's ownership generation, so a full-screen
  program draws only while it holds the foreground and learns of every
  handover without asking on a timer.

Kernel host tests prove the exclusivity (two tasks cannot both drain, the
refused reader consumes nothing), the handoff transfer, a shell holding its
own console and taking it back, the bystander steal refusals, the input-mode
gate, the pty slave's gate, the `Foreground` edge, and both no-wedge paths
(exit release and gate healing).

## Toward the live desktop session (Stages D7a–D7c)

Stage D7 (`plans/DISPLAY.md`) is the display-client present path: a
user-space window-manager session presenting composited frames to a
user-space display-driver service, zero-copy and lease-gated end to end.
Its kernel surfaces are live:

- **Park on seat input, never poll.** The wait-set accepts a `SeatInput`
  member (`waitset_ctl`, kind 3, `id` = seat id), owner-checked at add
  against the seat's live lease with the same oracle-free `NotFound` the
  other member kinds use. The member is ready when the seat's keyboard,
  pointer **or** touch channel holds a record — and when the caller *loses* the
  lease (release, administrative revoke, display hot-removal), so a
  parked session wakes, observes the typed `SeatRevoked`/`SeatNotOwner`
  on its next drain, and tears down instead of parking forever. The wake
  rides the registry's inject and revoke paths; only sets holding a
  `SeatInput` member join the seat wake queue, so pointer-rate wakes
  never touch unrelated waiters.
- **The per-present check is `call_peer_seat`** (`abi-v1` 83): while a
  present request is in service (between `call_recv` and `call_reply`),
  the display service asks the kernel what the named seat is to the *in-flight
  caller* and receives the generation of the live lease it holds, zero where it
  holds none and the seat is given to it, or
  the typed refusal. The trust shape is exactly `call_peer_origin` — a
  server learns seat facts only about a task it is actively servicing —
  so seat ownership is never enumerable, and the answer is fresh at
  check time exactly like the kernel-side present gate.
- **Frames travel by grant, not by copy.** The session shares its frame
  region with the display service through `shm_grant` (`abi-v1` 82): an
  endpoint-directed, `CAP_SHM`-gated, audited delegation that mints the
  endpoint's live serving task its own unforgeable handle, which it maps
  with `shm_map_from` naming the delegating process —
  never a raw (recyclable) PID, and never a handle a bystander could
  use.

On top of those surfaces, the display-service protocol and its engine
are live (stage D7b):

- **The wire protocol** is `tairix_abi::display_ipc`: one reserved,
  squat-protected rendezvous (`DISPLAY_ENDPOINT`, bindable only under
  `CAP_IPC_BIND_PRIVILEGED`) serving fixed-width, fail-closed requests:
  `Query` (→ the mode and the rate it scans at), `Configure { mode, events port }`,
  `Present { buffer, damage }`, and the layer and pointer requests
  (`QueryPlanes`, `AllocBuffer`, `LendFrames`, `FreeBuffer`, `PresentLayers`,
  `SetCursor`, `MoveCursor`, `HideCursor`). Requests carry the seat id
  in-protocol; every reserved tail is zero-checked, and the decoders are
  fuzzed alongside the other ABI decoders.
- **The driver allocates what its hardware reads.** `Configure` has the
  driver allocate the presenter's frames — DMA-capable memory wherever
  the device itself reads a buffer, plain shared memory where the driver
  copies from it with the CPU — and grants each to the configuring caller
  alone (`shm_grant_peer`).
  A present names a buffer, never pixels: nothing is mapped, allocated or
  copied per present.
- **One definition of the semantics.** The `lib/display` crate hosts
  both halves over injected seams: the `DisplayServer` engine a display
  driver's `Run` binary hosts (decode → `call_peer_seat` lease gate on
  every request but `Query`, which whoever the seat is given to may make
  before taking it → exact-mode validation → the `Display` trait) and the
  `DisplayClient`/`RemoteDisplay` client the desktop session presents
  through — `RemoteDisplay` implements `tairix_display::Presenter` over
  its mappings of the granted frames, tracking what each frame lacks so a
  present copies into the frame it draws next only the pixels that need
  refreshing.
- **Frames are bound to the lease that configured them.** `Configure`
  records the granting lease's generation; a `Present` under any other
  generation (a revoked or re-acquired seat) is refused until the new
  owner reconfigures, and a configuration whose lease ended is released,
  its buffers freed once the device has let them go — one owner's frames
  can never scan out under another's lease.
- **Damage travels end to end.** A present carries the changed
  rectangles from the compositor — which reports its composited damage as
  a disjoint set — through the protocol to the driver, which moves only
  those (a framebuffer's blit, virtio-gpu's transfer and flush), so a
  small update touches only its own scanlines. A frame is presented
  **once**, naming every rectangle it changed, so scattered damage costs
  those rectangles rather than one round trip each and a copy of the box
  between them.
- **A display's surface is discovered, never assumed.** A display-class
  hardware node can now carry a `Framebuffer` resource — a
  geometry-carrying, `CAP_MMIO_MAP`-gated scan-out window (the FDT
  `simple-framebuffer` model normalised into the hardware tree) whose
  validated mode the autoloaded display service reads through
  `sole_framebuffer` before mapping the window through `mmio_map`.

Both `Run` binaries hosting those halves are live (stages D7b–D7c):

- **The framebuffer service process** (`drivers/display/framebuffer`)
  resolves its granted scan-out surface through `sole_framebuffer`,
  binds the reserved `DISPLAY_ENDPOINT` under `CAP_IPC_BIND_PRIVILEGED`,
  and serves the engine from a waitset-parked loop — never a busy poll —
  ending fail-loud through `tairix_drvrt::exit`. The loop is `lib/display`'s one
  `service` definition, which every display service runs; it also parks on
  the kernel's `DisplayLease` notice, so a configuration whose lease ended is
  released at once and a display left switched off is lit again.
- **The desktop session process** (`userland/gui/session`, stage D7c)
  is the client half: it acquires the boot seat's lease
  (`display_acquire`), performs the bring-up handshake (query →
  configure → map the frames the driver granted), and then runs the
  desktop shell from a `SeatInput` wait-set park: each wake drains the
  owned seat's pointer and keyboard channels through the fail-closed
  record path, pumps the decoded events through the compositor and
  taskbar, and presents the composited damage by frame buffer. The
  pointer drain stops at each button edge and the keyboard drain as soon
  as the seat changes hands, because routing an edge can give the seat
  to a menu chain or the lock. The rest of the pointer queue then goes to
  the new holder in the same wake, against the same instant, so a
  gesture an edge split is still timed as one; only what the lock is
  handed waits for the lock's own wake. Losing
  the seat — the typed `SeatRevoked`/`SeatNotOwner` on any drain or
  present — tears the session down fail-loud (reason on `stderr`, a
  reserved exit code, an owner-checked release); it never spins or
  repaints without a live lease.

Stage D7d (`plans/DISPLAY.md`) proves the whole chain end to end in the
autoload QEMU vertical: the boot display node, the autoloaded framebuffer
service, the fixture account chosen and its password typed at the
graphical login screen the vertical's unconfigured `os.loginType` puts up
(which starts the desktop session component, `desktop.app` in the
component store), the spawned
session's first present — witnessed by the service's one-shot
`FIRST_PRESENT` record — and a host-side QEMU screendump asserted to be
dominated by the theme's desktop colour, so the composited frame
demonstrably reached the scan-out surface.

## The display follows its output (Stage D12)

A display's output arrives, leaves, or runs another mode under a running
seat: a monitor plugged in, unplugged, or swapped for another. The display
service announces each move on `NoticeTopic::DisplayOutput` (a counted topic
only its process may publish, readable by anyone, which says only *that* the
output moved), and answers what it runs now through `Query`, for whoever holds the seat
or is given it: a mode, or none.

The desktop session parks on the announcement, and on a present refused
`Stale` (frames no longer the output's) or `NotFound` (a restarted service
holding none) it stops presenting until the next one, so a service that
refused frames without announcing anything can make it wait but never spin.
On the announcement it converges once:

- **No output:** it gives its frames back and composes nothing. The seat, the
  windows and the desktop record stay as they were.
- **The mode its frames hold:** the whole output is owed to the display
  again.
- **Another mode:** it establishes frames for it and re-lays everything the
  screen's size shapes — the bar, the backdrop and its icons, the windows, the
  prompts, the pointer, the caches a screenful bounds — then publishes the
  desktop record. A resolution trial is declined, and a screensaver is taken
  down and started again over the new screen. The lock redraws itself over the
  screen now drawn before the next composite, and while it cannot, nothing is
  presented.

A session that comes up or resumes with no output connected comes up
dormant and follows the first output that arrives. The login screen follows
the same way: frames established afresh on every announcement that names an
output, and its screen rebuilt in place for a new mode, keeping the account
chosen and anything typed.

A present the display's device does not answer in time is refused
`DeviceOffline`, or `Busy` where it has answered what it was late with before
and is only behind, and moves nothing: the frame stays owed and is asked for
again. A machine that was stopped, or whose host was short of time, so loses
nobody's work. The desktop session records that the device does not answer
(`DISPLAY_SILENT`, event 20060) and that it answers again (`DISPLAY_ANSWERED`,
20061), and ends only once it has asked for ten seconds and had no answer at all;
the login screen asks for as long as it takes.

## The display surface follows the live lease (Stage D8)

A seat's lease decides *two* things, not one: where the seat's input goes
**and** who paints the seat's display surface. `tairix_seat::Route` is that
single decision — `Text(idx)` means the seat's keyboard drains to console
`idx` *and* console `idx` owns the surface; `Desktop(owner)` means the owner
takes both.

This matters because the kernel's framebuffer text console
(`lib/fbcon`, driven by `kernel/arch/<target>`) and the user-space display
service present into the *same* physical scan-out memory. Without arbitration
two presenters write one surface: a diagnostic any program writes to an
inherited console `stderr` is parsed by the kernel console and blitted
straight over the desktop's composited pixels.

**Retained, not discarded.** A hidden console keeps interpreting everything
written to it into its retained cell grid and touches no pixel; taking the
surface back repaints the whole screen from that grid. So text that arrived
while a graphical session held the screen is not thrown away — it is on
screen the moment the
session ends. A user who runs `desktop` from a shell and later leaves it
returns to that shell exactly as they left it, with whatever the session
reported printed beneath.

**A hand-over between two graphical presenters shows neither of them.** A
lease does not always end because the user is going back to text: the login
screen releases the seat so the authority can start a desktop on it, and a
desktop releases it so the login screen can come back for another account.
Repainting the retained text into that gap would flash a minutes-old screen
between two frames of black, and leaving the outgoing frame there would show
one principal's screen to the next. Only the releasing owner knows which case
it is, so `display_release` carries a second argument — a
`ReleaseSurface` — and the kernel never guesses:

| `ReleaseSurface` | Surface | Used by |
| --- | --- | --- |
| `Text` | the console takes the screen back and repaints its retained grid | any exit back to a text session, and every failure path |
| `Handover` | the screen is cleared and held cleared | a clean greeter exit after a verified secret, a clean desktop exit, and the fast-user-switch step-aside |

The blank is **not** a lockout, and a `Handover` is not a grant of one. The
console is only quiet, not silenced: it keeps its retained grid, and the first
thing a **program** writes to it — a failure message, a text login, a shell
prompt — takes the screen back whole. So a hand-over whose
successor never arrives shows the reason it failed rather than a dark
machine, and the disposition binds only the outgoing owner's *own clean*
release.

**A screen given to one program waits for it.** While the seat is given to one
process that has yet to take it (Stage D14), the successor is on its way, and
whatever a program writes meanwhile — a service's complaint, or the successor's
own about a setting it could not use — is kept with the retained text instead of
flashing the whole text screen up between two graphical ones. Once that process
has ended, the screen waits for whoever gave it the seat to say who is next. What
was written is shown the moment the seat is given to nobody or to a login session,
or nobody is left to say: the login service leaves it to nobody before it prompts on
the text console, and before it says why a desktop could not start. A process that
neither comes nor ends leaves the screen dark, as one that took it and drew nothing
would.

**Text taking the screen back ends the hand-over**, for everyone waiting one out:
the lease then says that the screen is the text console's. A display driver showing
nothing for a presenter that never came shows the console again, sound is anybody's
room, and a login on the text console is at the machine.

The one thing that does **not** reclaim it is a kernel diagnostic. On a
shippable image the kernel's diagnostic sink renders onto the same
framebuffer, and the authority audits a routine record — "desktop session
ended" — in precisely this gap; taking the screen for it would replay the
whole retained boot log between the two sessions, which is the flash the
hand-over exists to prevent. The record still reaches the retained grid and
the log, and appears the moment anything shows that grid again. A screen a
user must read is a program's output; a screen the kernel is merely noting
something on is not. An eviction
(`seat_revoke`) and a dead owner's reclaim always restore the text console,
so a wedged or hostile presenter cannot leave the screen dark by claiming a
hand-over and exiting — nor by asking for one when it acknowledges its
eviction: that release is refused `SeatRevoked` and leaves the screen with
the text console.

The transition is driven by the seat registry itself, under the seat's own
state lock, so it cannot be forgotten at a call site and two CPUs racing to
change ownership cannot leave the surface with the loser's answer:

| Lease event | Surface | Input channels |
| --- | --- | --- |
| `display_acquire` | handed to the session | purged before the new owner can read |
| `display_release(Text)` | repainted from the retained grid | purged |
| `display_release(Handover)` | cleared, and held cleared | purged |
| a program writes to a cleared screen nobody is on their way to | repainted, ending the hand-over | — |
| the seat given to one process, cleared | held cleared whatever programs write, that process's end included | — |
| the seat then given to nobody or a session, or its giver gone too | what was written meanwhile is shown, ending the hand-over; cleared where nothing was | — |
| `seat_revoke` | repainted | purged |
| owner task exits, faults, or is killed | repainted | purged |
| `seat_switch` on an unowned seat | moves to the new foreground console, ending a hand-over | — |
| refused acquire / release, a non-owner | unchanged | unchanged |

The kernel's text console belongs to the **boot** seat (`SEAT_PRIMARY`),
because the surface it paints is the one the architecture port brought up at
boot. A discovery-created seat carries no kernel text console, so a session
that takes a second head leaves the boot console painting its own screen.

**A dead owner never keeps the seat.** `SeatRegistry::release_owned_by` runs
from the shared task-exit reclaim — the same path that releases a dying task's
IRQ lines, endpoints, shared memory, wait-sets, and console foreground
ownership — so a session that is killed, faults, or is force-quit and never
runs its own `display_release` still gives the screen and the keyboard back.
It also clears a pending revocation naming the dead task, so a later task
cannot inherit an eviction it never earned, and emits one
`SEAT_LEASE_RECLAIMED` audit record per reclaimed seat. Without it such a seat
would stay `Held` by a task that no longer exists: input routed to a channel
nobody drains, every later `display_acquire` refused `SeatBusy`, and the last
composited frame frozen on the display with no way back to text.

**Undrained input never outlives its lease.** Both desktop input channels are
zeroed at every lease **end** — a keystroke that transited the ring may be a
passphrase typed at a lock screen, and memory that held a credential is zeroed
once it is no longer the holder's — *and* at every **acquire**, so an incoming
owner can never read a record it did not produce whatever path ended the
previous lease. The routing decision and the delivery are taken under one
guard, so a record decided for the outgoing owner cannot land in the channel
after the next owner has acquired it.

**A panic always gets the screen.** On a port whose log sink renders to the
framebuffer, a kernel oops raised while a session holds the seat would
otherwise land in a hidden console's retained screen while the user stares at a
frozen frame, so `panic_dump` reclaims the surface before it writes anything —
the `console_unblank` a fatal fault deserves.

The reclaim is a *separate* operation from the lease handover
(`ConsoleWrite::reclaim_surface` rather than `set_surface`), and the difference
is only what each does when the surface is contended. A lease transition
**waits**, because a skipped hide would leave the console painting over the
session's frame. A panic **gives up**, because the panicking CPU may itself be
inside the console's renderer, and waiting there would hang the machine with no
report at all — including on a build whose report would otherwise have reached
a serial console untouched. Losing a repaint is the lesser failure; the record
still reaches its log sink.

**The lease is a notice the seat's device services follow.** Every row above
that changes the lease or ends a hand-over — a `seat_switch` included — moves the
boot seat's `DisplayLease` notice (`docs/src/abi/notice.md`), whose payload
says whether the seat is held, handed over, or back with its text console, and
names the login session its holder lies within. The display service follows
it to release a dead lease's configuration, and to show the console again where text
took the screen back; the audio service follows it to
mix only that session into the seat's speakers (`docs/src/userland/audiod.md`).

## Observing seats

The seat inventory is exposed through the System Information API — never
a `/proc`-style file. The `SEAT_LIST` query (`sysinfo-v1` id 12, gated on
`CAP_SYSINFO_HW` and audited, like the hardware tree) returns one
`SeatRecord` per seat: seat id, the owning process (with an explicit
owned/unowned flag — an unowned record carries no owner), the monotonic
lease generation, and the foreground console. The kernel serves the
underlying `IntrospectDomain::Seats` snapshot directly from its seat
registry, paging by whole record — the boot seat first, then every
discovery-created seat in creation order; the `sysinfod` broker scopes
and audits the query, and `sysinfo seats` renders the table.
