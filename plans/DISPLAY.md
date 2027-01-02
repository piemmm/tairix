# DISPLAY.md — Seat ownership: the display/console locking model

This is a staged build plan for TAIRiX's **seat** subsystem: the exclusive,
owner-tracked, revocable ownership of a physical display + keyboard + pointer,
and the controlling-terminal / foreground arbitration for the text consoles
that share one. It is **binding under `AGENTS.md`** — read `AGENTS.md`,
`PLAN.md`, and `plans/PI.md` (P11, "input follows the surface owner") first;
every rule in all three applies here without exception.

It exists because the console/graphics *ownership and locking* story is not
yet at parity with Linux (DRM master + `logind` seats + tty controlling
terminal), and because the charter's fail-closed, capability-first, no-ambient
model lets us do it **better** than Linux rather than merely copy it. The
foundations already in the tree — capability-gated framebuffer/input, the
kernel-arbitrated seat registry, fail-closed streams — are sound; this plan
adds the missing *arbitration* layers on top of them, evolving the existing
seams in place (`AGENTS.md` §2.13), never bolting a second model beside them.

## Ledger

| # | Stage | Status |
|---|---|---|
| **D1** | `lib/seat`: the arch-neutral seat model | done |
| **D2** | `InputFocus` folded into a per-seat sink; owner-checked `display_*` | done |
| **D3** | `CAP_SEAT_ADMIN`, `seat_switch` / `seat_revoke`, and `seatmgr` | done |
| **D4** | The present right derived from the live lease | done |
| **D5** | Per-console controlling owner and foreground handoff | done |
| **D6** | Multi-seat and hotplug | done |
| **D7** | The display-client present path: kernel surfaces, the display service, the desktop session binary, end to end (D7a–D7d) | done |
| **D8** | The surface handover: who paints the seat's pixels | done |
| **D9** | The display's power follows its configuration: `SetPower`, the kernel's display-lease notice, one service loop for every display driver, and the Pi's firmware power switch | done |
| **D10** | A user-settable UI scale | done |
| **D11** | A user-settable desktop resolution, resampled onto the unchanged output | done |
| **D12** | The display follows its output: no output, an output arriving and leaving, a new mode announced, and every client converging onto it | done |
| **D13** | The seat reads its keyboards: key edges from every driver, one keyboard state per seat, a release that types what its press did, channels that never lose a release, and a window that chooses how it reads the keyboard: its text, its text and the keys held, or raw | done |
| **D14** | A seat is given to one party at a time and nobody else may take it: `seat_give`, a spawn's seat gift, and the login service giving the screen to each session | done |

## 0. Scope and decisions (binding for this plan)

- **The seat is a first-class kernel object with a tracked, exclusive owner.**
  Since D2 this is enforced: `display_acquire` / `display_release` bind and
  check the kernel-attested owning process on the kernel seat registry
  (`kernel/core/src/seat.rs`, which replaced the owner-less `AtomicBool`
  `InputFocus` arbiter), so a held seat is never displaced
  (`Errno::SeatBusy`), a release is owner-checked (`Errno::SeatNotOwner`),
  and the `CAP_DISPLAY` rustdoc states exactly the enforced, owner-checked,
  revocable behaviour — the doc is true, not an over-claim (`AGENTS.md`
  §5.4, §23.1).

- **We evolve `CAP_DISPLAY` in place; we do not add a `v2` syscall pair.**
  TAIRiX has not shipped, so `abi-v1` is still mutable (`AGENTS.md` §9,
  §2.13). `display_acquire` / `display_release` (`abi-v1` numbers 23 / 24)
  gain owner semantics in place, and every caller is updated in the same
  change. No shim, no `display_acquire2`, no compatibility flag.

- **Exactly one new capability, and only where a coarser one will not do.**
  Per capability-minimalism (`AGENTS.md` §5.2), the *ownership* of a seat
  stays gated by the existing `CAP_DISPLAY` (owning the surface is exactly
  what it already means). Only the **seat-multiplexing authority** — the
  `chvt`/`logind`-equivalent power to switch which session is foreground
  across *all* seats, to say who may take one next, and to *forcibly revoke* a
  wedged owner — is a genuinely
  new security boundary over a *group* of resources (every seat, every
  session's focus), so it becomes `CAP_SEAT_ADMIN`, introduced **in the same
  stage as the seat-manager service that holds it and the switch/revoke
  entry points that enforce it** (§5.2 rule 2 — no capability ahead of its
  holder). No other new capability is added; framebuffer mapping stays
  `CAP_MMIO_MAP`, input read stays `CAP_INPUT_READ`, input injection stays
  `CAP_INPUT_INJECT`.

- **Fail closed, always** (`AGENTS.md` §5.4, §2.9): a non-owner's
  acquire/release/present is denied (a typed `Errno`, never a silent flip);
  an unowned seat routes input to its text foreground, never to a stale
  desktop channel; a revoked owner's subsequent present/read denies rather
  than reaching the framebuffer. No panic on any of these paths.

- **No target coupling** (`AGENTS.md` §2.20): the seat object, its owner
  table, the lease/revoke logic, and the foreground arbitration are
  arch-neutral `kernel/*` + `lib/*`. A concrete display's framebuffer still
  arrives by discovery (`plans/PI.md`); the seat layer never names a board.

- **Headless stays first-class** (`AGENTS.md` §17.3): a build with no display
  node has a text-only seat (a console foreground with no desktop owner ever
  possible), and no `userland/gui/*` edge is introduced into the seat layer.

- **No stubs** (`AGENTS.md` §15.1): each stage ships code **plus** tests
  **plus** docs, and is "done" only when the whole-project gate (§7) is green.

## 1. The gap this plan closes (against Linux)

| Concern | Linux | TAIRiX today | This plan |
| --- | --- | --- | --- |
| Exclusive display owner | DRM master per-`fd`, revocable | kernel-tracked owner task id (D2) | + revocable lease enforcement end-to-end |
| Who may take a free display | the first opener of the node becomes master; `logind` hands devices to the active session | any holder of `CAP_DISPLAY` | only the party the seat is given to (D14) |
| Steal-focus protection | master check in ioctl | owner-checked acquire/release/read (D2) | + owner-checked present |
| Present ↔ ownership coupling | scanout gated by master | `CAP_MMIO_MAP` decoupled from `CAP_DISPLAY` | present right derived from the live seat lease |
| Seat multiplexing (VT switch) | `chvt`/`VT_ACTIVATE`, `logind` seats | single text-vs-desktop boolean | `CAP_SEAT_ADMIN` foreground switch across sessions |
| Controlling terminal / foreground | session leader + fg pgroup + `SIGTTIN/TTOU` | inherited fd table + `CAP_CONSOLE_READ` gate | per-console controlling-owner + fg handoff, capability-gated |
| Multi-head / multi-seat | DRM connectors + `logind` seats | `consoles[0]` == "the display" | N independent seat objects, one owner each |
| Text console vs. graphics on one surface | `KD_GRAPHICS` console mode (console_ioctl(2)) | kernel fbcon paints the scan-out unconditionally | surface handover derived from the same lease; text **retained** and replayed, and a graphical hand-over held blank instead |
| Owner dies without releasing | master drops when the `fd` closes | nothing — the seat stays held by a dead task | task-exit reclaim of the lease, the surface, and the queued input |

## 2. Design — "better than Linux"

TAIRiX improves on Linux on the axes the charter already privileges:

1. **The owner is an unforgeable kernel fact, not a coarse capability grant.**
   Linux's master is a per-`fd` flag; TAIRiX records the *owning process id* on
   the seat and checks it on every ownership-changing call, so the "cannot
   steal focus" guarantee holds even if two principals legitimately hold
   `CAP_DISPLAY` (two graphical sessions). No ambient authority (§4).

2. **A lease is revocable and revocation is observable.** Instead of Linux's
   coarse DROP_MASTER, the seat lease is an object the owner holds; a
   `CAP_SEAT_ADMIN` holder (the seat manager) can **revoke** it (e.g. to
   switch sessions or to reclaim a wedged owner). After revocation the old
   owner's present/keyboard-read **fail closed** with a distinct typed error,
   so a well-behaved compositor learns it lost the seat rather than scribbling
   over the new foreground. The revoke is a security-relevant decision logged
   with a stable event id (`AGENTS.md` §19.4).

3. **The present right is *derived from* the live lease, not a separate,
   forgeable capability.** Mapping the framebuffer (`CAP_MMIO_MAP` to the
   display driver) and *owning the seat* (`CAP_DISPLAY`) are decoupled today,
   so "I can write pixels" and "I own the screen" are two different facts.
   This plan makes scanout/flip the driver performs on behalf of a client
   gate on the client's *current* seat lease: a client whose lease was revoked
   cannot present even though its framebuffer mapping still exists. Linux
   relies on the compositor cooperating; TAIRiX enforces it.

4. **Controlling-terminal arbitration without signal races.** Linux uses
   `SIGTTIN`/`SIGTTOU` and a foreground process group, historically racy and
   spoofable. TAIRiX makes the *controlling owner* of a text console a
   kernel-tracked task id: only the console's foreground owner drains its
   input queue; a background reader is denied (fail closed) rather than
   stopped by an async signal. Foreground handoff is an explicit,
   capability-checked call, not an ambient side effect of `tcsetpgrp`.

5. **Seats are independent objects.** A machine with two displays is two
   seats, each with its own owner, lease, foreground console set, and input
   routing — the DRM-connector + `logind`-seat idea, but as one uniform
   kernel object rather than two subsystems glued in userspace. Hotplug
   adds/removes a seat through the same hardware-tree discovery path
   (`plans/PI.md`, `AGENTS.md` §18.4); no reboot.

6. **Secret hygiene is already ahead** and is preserved: the desktop keyboard
   channel zeroes drained records in place; the seat layer keeps that and
   extends zeroing to any per-seat input buffering it adds (`AGENTS.md` §4).
   The same rule already binds the seat's *pixels*: the desktop's rasterised
   caches (cursors, notification glyphs, window furniture) are charged to
   the owning seat and wiped on release, and a window's content surface is
   overwritten before it is dropped — whether it is released to reclaim
   memory or torn down on logout or seat loss. A revoked or ended seat
   leaves no readable frame behind.

## 3. Layering (one-way edges, `AGENTS.md` §17.4)

```
lib/abi        → seat ABI types: SeatId, SeatState, lease/revoke error codes,
                 the seat sysinfo query record. ABI-disciplined (§9): versioned,
                 hashed, frozen on the first release.
lib/seat       → lib/abi, lib/* only. The arch-neutral seat model: the owner
                 table, lease grant/revoke state machine, per-seat foreground
                 console set, and the input-routing decision. no_std, host-tested.
kernel/core    → lib/seat, kernel/* : hosts one seat registry per running
                 kernel (src/seat.rs — the folded-in per-seat input-routing
                 sink) and wires the display_* / seat_* syscalls.
drivers/display/* → present gated on the caller's live seat lease (via lib/abi
                 seat handle passed through DriverHost); never names a board.
userland/system/seatmgr (new) → holds CAP_SEAT_ADMIN; switches foreground and
                 revokes leases. A system service, not GUI (headless-safe).
userland/gui/wm → holds CAP_DISPLAY; acquires/renders/releases its seat only.
```

`lib/seat` is arch-neutral and shared, so the owner/lease logic has exactly
one definition (`AGENTS.md` §2.2); the in-kernel registry and the userspace
seat manager both build on it, never re-deriving the state machine.

## 4. Capabilities and ABI

- **`CAP_DISPLAY` (existing, id 23) — evolved in place.** Still the gate on
  `display_acquire` / `display_release`, but those now bind the acquiring
  task id as the seat owner and check ownership on release/present. Its
  rustdoc is rewritten so the enforced behaviour matches the claim (the doc
  no longer over-promises; it states the owner-checked, revocable lease).

- **`CAP_SEAT_ADMIN` (new) — introduced with its enforcement point (D3).**
  Guards the *group* authority to switch the foreground session across seats,
  to say who may take a seat next, and to forcibly revoke a lease — a real
  security boundary over every seat, not a single object (§5.2 rule 1). Its
  holders are the seat-manager service, added in the same stage (§5.2 rule 2),
  and the login service (D14). No existing capability
  expresses "administer all seats" at this granularity (§5.2 rule 3):
  `CAP_DISPLAY` owns *one* surface, `CAP_INPUT_*` route input, none can
  revoke another principal's lease.

- **New syscalls (ABI-disciplined, `AGENTS.md` §9 — versioned, hashed,
  generated into the C view, frozen on release):**
  - `seat_switch(seat_id, target_session)` — gated `CAP_SEAT_ADMIN`;
    fail-closed foreground handoff, logged.
  - `seat_revoke(seat_id)` — gated `CAP_SEAT_ADMIN`; revoke the current
    lease, logged; the old owner's next present/read denies.
  - `seat_give(seat_id, pid)` — gated `CAP_SEAT_ADMIN`; the one live child that
    may take the seat, or nobody, logged (D14).
  - `seat_query` folded into the System Information API (`AGENTS.md` §16.6)
    behind a privileged query (`CAP_SYSINFO_HW`-class): enumerate seats,
    owners, foreground console — never a `/proc`-style file (§16.1).
  - `display_acquire`/`display_release` keep their numbers (23/24), gain
    owner semantics, and return typed errors (`PermissionDenied` for a seat the
    caller is not given, `NotOwner`, `SeatBusy`,
    `SeatRevoked`) instead of always `Ok`.

  The syscall table stays generated from `lib/abi/src/syscalls.rs`
  (`AGENTS.md` §9); `cargo xtask abi-check` / `c-header` must stay green.

- **The seat's desktop record is deliberately ungated.**
  `tairix_abi::desktop::DesktopInfo` — the screen extent, the UI scale, and
  the active appearance — reaches an application over the window channel it
  already holds: `WindowRequest::Connect` answers it, and the `Desktop`
  system notice (`plans/NOTICE.md`) carries each change the session makes to
  it. **Do not add a capability to it.** It describes
  the caller's own seat, names no other principal's data, and authorises
  nothing; gating it would only force every application back to guessing at
  facts the user can see by looking at their monitor, which is precisely the
  defect it exists to remove. The display service's own `Query` stays gated by
  the seat (D14): that one is a step toward *driving* the output, not describing
  it.

## 5. Work breakdown (stages)

Each stage is a reviewable chunk that ships code + tests + docs and is not
started before its predecessor is green on the whole-project gate (§7). At the
end of each stage, write the continuation prompt for the next to
this plan (overwrite each time), recording what landed
and the exact next work, in the style of the other plans' continuation
prompts. Plan files state current state, not history (`AGENTS.md` §13).

### Stage D10 — a user-settable UI scale

The compositor owns the output's `Scale`, the session reports it in
the desktop record, and every application and session-drawn surface resolves
its lengths through the reported value. The user chooses it: it is the `scale`
key of the user's desktop settings (`lib/wallpaper`), set from Settings'
Appearance pane, and the session applies a change through
`DesktopShell::set_scale` and the existing `publish_desktop`.

### Stage D11 — a user-settable desktop resolution

The graphical desktop draws at a resolution the user chooses at or below the
output's own, and the compositor resamples it onto the output's unchanged
mode. The display service, every display driver, the scan-out frame, the text
console, the panic path and memtest never see it. A fixed-pixel panel scales
any mode but its native one anyway; doing it in the compositor's own frame
conversion makes it work on every output the desktop drives — the Raspberry
Pi's firmware framebuffer and HVS included — with no driver change.

- **Modes.** `tairix_geometry::desktop_modes(output)` offers the native size,
  then each standard VESA/CEA size smaller on both axes, at least 640×360,
  whose aspect is within 1% of the output's, so the picture fills the output
  undistorted and nothing is letterboxed. `DesktopInfo` carries the output's
  size beside the desktop's, so an application derives the same list from the
  record it already follows.
- **The setting** is `resolution` in the user's desktop settings
  (`lib/wallpaper`): `native`, or a `WxH` from the standard set.
  `Resolution::on(output)` falls back to native on an output that does not
  offer the stored size, so a stored size never strands a session on another
  monitor.
- **The compositor.** `Compositor::set_desktop_size` sizes the back buffer and
  the frost plane to the desktop and keeps the scan-out at the output; it
  refuses a zero size, one larger than the output, or an allocation that
  fails, and changes nothing when it refuses. While the two differ, compose
  writes the back buffer only, and each composed rectangle, widened by
  `resample_reach` so every output pixel whose filter reads it is recomputed,
  is resampled onto an output-sized picture by `lib/raster`'s one resampler,
  banded across the job runner. The picture is kept between frames, so a fade
  re-encodes it without resampling. The accelerated layer path is not used
  while scaled. `screen_rect` is the desktop's rectangle: every layout, hit
  test and pointer reads desktop pixels.
- **Convergence.** Outside a trial the drawn size converges on
  `settings.resolution.on(output)` — at bring-up, on every adopted settings
  change, and on resume, which re-publishes the desktop record. It waits while
  a settings publish is outstanding, and while the screen is locked or a
  screensaver is up, whose surfaces cover the size they were drawn at. A
  resize re-lays the bar, backdrop and icons; refits every window (fullscreen
  covers the desktop, maximised fills the work area, restored is held inside
  the work area and shrunk only where it does not fit, a transient is moved
  back within reach at its own size); takes down any menu chain or tooltip;
  holds the pointer on the desktop; publishes the desktop record; and
  announces `DESKTOP_RESIZED` once a frame shows the desktop whole at its new
  size, its wallpaper fitted and settled. A frame drawn smaller than its
  output is counted in desktop pixels, so its totals obey the same rules as
  an unscaled frame's.
- **The trial.** A pinboard apply whose resolution resolves to a size other
  than the one the setting in force draws is held — behind a lock or a
  screensaver it is answered `Busy` — and the size is drawn at once under a
  session-owned prompt, *Keep this resolution?*, counting 15 s down on a park
  deadline from its first frame on screen, with *Keep Changes* focused and its
  buttons armed after the alert delay. Keep merges the held request over the
  settings then in force and persists it under the held call, and the size
  stays drawn until the store answers that call. Revert, `Escape`, the
  countdown, and a trial the session abandons (switching user, logging out,
  locking) answer the call `Errno::Declined`, and convergence draws the
  settings' size again and puts back every window the trial's refit moved
  that nothing has moved since (`Compositor::restore_placements`). While a
  trial or its kept write is open, every other pinboard apply is answered
  `Busy`. A key held when the keyboard moves to the prompt does not repeat
  into it. `TRIAL_SHOWN` and `TRIAL_CONCLUDED` (`kept`, `refused`,
  `reverted`) witness it.
- **Session prompts** open at `prompt_origin`: centred, a third of the way
  down, and wholly on any screen they fit. The two-button prompts (this one
  and the confirmation) are one `ChoicePrompt`, drawn no wider than the screen
  with the message wrapped, so neither button is stranded; the credential
  prompt keeps its fixed layout.

Settings composes the choice on its Displays pane
(`plans/NEW-DESKTOP-SETTINGS.md`).

### Stage D12 — the display follows its output

A display drives whatever its output is now: nothing while no sink
is connected, and otherwise the mode its driver chose for the sink it has —
the sink's preferred mode where the pipe carries it (`plans/SOUND.md` §Native
HDMI on the Pi 4). The output is the driver's to know and to choose, and it
moves when a sink arrives, leaves, or offers another mode. D11 lets the user
draw the desktop smaller than the output; D12 lets the output itself move
under a running session.

- **The output.** `Display::output` answers the mode the output runs, or
  `None` while there is none. It moves only across `Display::service_events`,
  which the service loop calls when one of the event sources the driver's
  `Run` handed `serve` fired — a `tairix_abi::driver::DeviceWake`, the
  interrupt line, port or posted call's reply an audio device channel parks on
  too. A display whose output never moves names no source and keeps the
  default, which does nothing. The driver quiets every source that fired
  whatever it answers, so a failing one cannot spin the loop.
- **The announcement.** `NoticeTopic::DisplayOutput` is a counted topic: the
  display service's count of output moves. The service announces it when it
  starts, resuming one past the count on the board so a client of an earlier
  instance converges onto this one, and after every `service_events` that
  moved the output — before it serves another request, so a refusal that
  follows a move always has its edge pending. Only the process bound to
  `DISPLAY_ENDPOINT` may publish it. Reading it is ungated: it says only that
  something moved, and what moved stays behind `Query`, which the seat gates.
- **The protocol.** `Query` answers the output: a mode, or none. A
  `Configure` whose geometry is not the output's mode — none included — is
  refused `Stale`, and so is a `Present` of frames whose mode is not the
  output's. Neither drops the configuration: it still ends with its lease and
  only then (D9), so its frames come back into use the moment the output runs
  their mode again, and the next `Configure` replaces them and lights the
  display. `QueryStats` reports the mode scanned out, or none.
- **Frames, one way.** A client takes its frames through
  `tairix_display::establish_display`: its event port, the configure that
  has the driver allocate and grant the frames, and their mappings, which
  the display it answers owns and unmaps when dropped.
- **The session follows.** It parks on the topic. A present refused `Stale`
  (frames no longer the output's) or `NotFound` (a restarted service holding
  none) suspends presenting until the next announcement, which both a move
  and a restart send, so a service that refused frames without announcing can
  make the session wait but never spin. On the announcement it converges once:
  - **No output:** it gives its frames back and composes nothing. A frame no
    one can see is work for nothing. The seat, the windows and the desktop
    record stay as they were.
  - **The mode its frames hold:** the whole output is owed to the display
    again (`Compositor::owe_output`); nothing is recomposed.
  - **Any other mode:** it establishes frames for that mode and re-lays
    everything the screen's size shapes, through the one re-lay a resolution
    change and a resume use too: the bar, the backdrop and its icons, the
    windows, the prompts placed on it again, any menu or tip taken down, the
    pointer held on it, the caches a screenful bounds re-held to it
    (`ReclaimCache::rebudget`), the desktop record published. An open
    resolution trial is declined, because it asked about an output that is
    gone, and a screensaver is taken down and started again over the new
    screen.

  The lock redraws itself over the screen now drawn before every composite,
  and while it cannot, the session presents nothing. A refusal of its own
  reconfigure leaves the session dormant with the reason stated, and the next
  announcement tries again. A session that comes up, or resumes, while no
  output is connected, or onto an output that moves before frames reach it,
  comes up dormant and follows the next announcement.
- **A silent device is borne.** A present the display's device did not answer
  (`DeviceOffline`) keeps its damage and is asked again each frame, so a
  machine that was stopped, or whose host was short of time, loses nobody's
  work. The session records the silence once and its end, and ends itself only
  once the device has been asked for ten seconds and answered nothing
  (`FrameReach`): while the screen is dark or nothing has changed it is asked
  nothing, and one that has answered what it was late with is only behind
  (`Busy`). The login screen asks again a frame later, then less and less often
  down to once a second, for as long as it takes; it and the desktop ask a dark
  display that was late with its wake again at that pace too (`Retry`).
- **The greeter follows** the same way at its scale. With no output it
  presents nothing. On every announcement naming an output it establishes
  frames afresh — the output may be a new sink, or a restarted service holding
  none of the old ones — and a new mode rebuilds its screen in place, keeping
  the account chosen and anything typed.
- **Proof.** Host tests at every layer: the codecs and the fuzzed round trip;
  the engine's refusals and the configuration they leave standing; the
  topic's authority and generation; the session's follow decision, the
  resume that comes back dormant, the lock covering a grown screen, the
  re-budgeted caches; and the greeter's in-place rebuild. No display the tree
  drives in QEMU can move its output. virtio-gpu, which can, is
  `plans/FIX-DISPLAY-ACCELERATION.md`'s; the HDMI engine's metal run
  (`plans/SOUND.md` SND19q) is the end-to-end acceptance.

### Stage D13 — the seat reads its keyboards

- **A driver reports keys, not text.** A keyboard driver injects a `KeyEdge`
  — which physical key went down or up — through `key_inject`; it holds no
  layout, modifier or lock state. The kernel seat reads every edge from every
  keyboard on it through one `tairix_input::KeyboardState`, so the keyboards
  on a seat share their modifiers, locks and layout, and a press of a key
  already down or a release of one not down is consumed unread.
- **Every key is a record.** The seat answers each edge with a `KeyInput`: a
  modifier, a lock and a key the layout names no value for carry no value
  rather than a separate modifier record, and a release carries what its press
  typed, so a reader pairs the two by value as surely as by position.
  `PhysicalKey` names only a key the HID page assigns.
- **No release is lost between the device and the application.** The
  keyboard and pointer channels keep a slot for the release of every press
  they queued and refuse a press they could not also take the release of;
  the session's hold-back never sheds a release.
- **A window chooses how it reads the keyboard.** `SetKeyboardMode` tells a
  window, while it holds the keyboard, the keys that type nothing beside its
  text (`TextAndHeld`), for a program that reads which keys are held; or hands
  it every key edge and repeats it nothing (`Raw`). The secure attention key,
  the capture chords and a lone tap of Meta stay the desktop's either way.

### Stage D14 — a seat is given to one party at a time

`CAP_DISPLAY` says a program may draw on a screen, and every account's desktop
holds it, so it cannot say whose turn a free screen is. Without a rule of its own,
a program of a session left in the background could take the screen in the moment
between a login screen's end and the next desktop, or a desktop's end and the next
login screen, and put a login screen of its own before the next person at the
machine.

- **The rule** is `lib/seat`'s: `SeatState::give` names the one `Grantee` that may
  acquire, and `acquire` refuses every other `Claimant` with `NotGiven`
  (`PermissionDenied`). A grantee is a process alone or a whole login session, by
  kernel-minted instance, so a reused process number inherits nothing. Every seat
  starts given to nobody, a hotplugged one included.
- **Two ways to give one**, both `CAP_SEAT_ADMIN`'s and both recorded as
  `SEAT_GIVEN`. `seat_give` (`abi-v1` 193) gives it to one live child alone, or to
  nobody. `SPAWN_FLAG_SEAT` gives it to the login session a spawn founds, as the
  child is admitted and before it can run: a session's programs exist from its
  first instant, so a gift made after the spawn could come too late for one. A
  desktop's own login session holds every application run on it, so a desktop is
  always given its seat alone.
- **A gift moves no lease.** Whoever is leaving finishes; one that will not leave is
  the administrator's to revoke.
- **A gift tells its party what screen it is for.** `SeatState::standing` answers a
  claimant's lease, or that it holds none and the seat is its to take, and
  `call_peer_seat` answers the display service the same: a generation, or `0`. `Query`
  is answered on either and every other request on a lease alone. Whoever is given the
  seat could take it and ask, so it is told nothing it could not learn, and it can have
  its first frame laid out before the last holder has gone.
- **A gift ends with its party.** The kernel takes it back as the process's record
  goes (`SeatRegistry::process_ended`), a program the loader refused included, and
  makes one only under the table that record is in, so a program on its way out is
  never left the seat.
- **A gift keeps the dark.** A screen cleared for a hand-over (D8) waits for the one
  process it is given to, and once that has ended for whoever gave it, who is to say
  who is next (`SeatState::is_awaited`, `ConsoleWrite::await_presenter`): the console
  keeps what programs write meanwhile instead of taking the screen back. A gift to
  nobody or to a login session is awaited by none and shows what was written, as does
  the giver's own end. A screen that is not cleared is never darkened by a gift.
- **The login service gives the boot seat** (`tairix_login::seat`): to each login
  screen and desktop as it starts it, to a text login with its spawn, to a session it
  brings back, and to nobody as a desktop steps aside, a program started for the
  screen is let go uncalled, a session cannot be woken, or it is about to write on the
  text console (`leave_to_text`). It calls nobody to a screen the last
  holder has not left, which it follows through the `DisplayLease` notice, and
  revokes a session's seat `SESSION_LEAVE_GRACE` after telling it that it may leave
  (`plans/NEW-DESKTOP-LOGIN.md` G4.2, G5.1).

A seat hotplug brought has no login service of its own, so nobody may take it.

### Stage D1 — `lib/seat`: the arch-neutral seat model

The dependency-free `no_std` crate `lib/seat` (`tairix-seat`,
registered in `AGENTS.md` §3 and the workspace) is the one seat state
machine:

- `SeatId` / `SeatOwner` (the kernel-attested task identity as an opaque
  newtype — `kernel/core` converts its `TaskId` at the boundary, keeping the
  §17.4 layering) / `ConsoleIndex` / `Lease { owner, generation }` /
  `SeatError { SeatBusy, AlreadyOwner, NotOwner, SeatUnowned, SeatRevoked }`.
- `SeatState { lease, foreground console }` with the total, fail-closed
  transitions: `acquire` (refuses `SeatBusy`/`AlreadyOwner`, mints a lease
  with a per-seat monotonic generation), `release` (owner-checked,
  `NotOwner` otherwise), `revoke` (admin path; returns the evicted owner for
  the audit log), and the owner-gated `access` check the present/keyboard
  paths will apply (D2/D4).
- Revocation is observable and acknowledgeable: the evicted owner's next
  `access`/`release` sees the distinct `SeatRevoked`; any fresh `acquire`
  (including the evicted task's explicit reacquire) clears the marker.
- `route()` is the folded-in input-routing decision: `Desktop(owner)` while
  held, `Text(foreground console)` while unowned — including immediately
  after a revoke, never a stale desktop channel.

Rustdoc on every public item; README tier `experimental`;
`docs/src/desktop/seat.md` describes the model. 17 host tests cover
acquire/release/revoke, non-owner and revoked-owner denial, both routing
directions, generation monotonicity, and foreground retargeting.

### Stage D2 — fold `InputFocus` into a per-seat sink; owner-checked `display_*`

The kernel seat registry (`kernel/core/src/seat.rs`,
`SeatRegistry`) replaced the owner-less `InputFocus` arbiter: it hosts
`tairix_seat::SeatState` under its own lock next to the text sink and the
bounded, zeroing desktop keyboard channel — one routing definition, driven
by `SeatState::route` (§2.2). `display_acquire` binds `caller.task_id` as
the owner and `display_release` is owner-checked; the typed refusals are
the `abi-v1` errnos `SeatBusy` (24), `SeatNotOwner` (25), `SeatRevoked`
(26) (a double acquire surfaces `AlreadyExists`), mapped from `SeatError`
in exactly one place (`seat_errno`) and generated into the C headers. The
desktop `keyboard_read` drain is owner-gated through `SeatState::access`,
so a non-owner `CAP_INPUT_READ` holder cannot siphon the owner's
keystrokes. The `CAP_DISPLAY` / `CAP_INPUT_READ` rustdoc, the syscall-table
and wrapper docs (`lib/rt`, `lib/abi-sys`), and
`docs/src/desktop/seat.md` state the enforced behaviour. Kernel host tests
prove a non-owner cannot steal/release/drain a held seat and a released
seat returns input to the text foreground.

### Stage D3 — `CAP_SEAT_ADMIN`, `seat_switch` / `seat_revoke`, and `seatmgr`

The single new capability `CAP_SEAT_ADMIN` (id 33) landed with
its two enforcement points and its holder in one change (§5.2 rule 2):

- `seat_switch` (`abi-v1` 70) retargets an unowned seat's foreground text
  console; the seat id and console index are
  validated against the live topology before any state changes (`NotFound`
  otherwise). `seat_revoke` (`abi-v1` 71) drives `SeatState::revoke` on
  the kernel registry: the seat becomes acquirable, input returns to the
  text foreground, and the evicted owner's next owner-gated call fails
  closed with `SeatRevoked`. Both are `CAP_SEAT_ADMIN`-gated at dispatch
  and audit-logged (`SEAT_SWITCHED` 4051; `SEAT_LEASE_REVOKED` 4052, with
  the evicted task id). Wrappers in `lib/rt`; `tairix_sys_seat_*` stubs in
  `lib/abi-sys`; C headers regenerated.
- `userland/system/seatmgr` (installed at
  `/System/Services/seatmgr.app/Run`, launched by PID 1, headless-safe) is
  the manifest holder. It binds the reserved `SEATMGR_ENDPOINT`
  (`tairix_abi::seat`, squat-protected) and serves the fixed-width
  `SeatAdminRequest` (`Switch`/`Revoke`), requiring each requester's
  attested origin to itself carry `CAP_SEAT_ADMIN` before forwarding — the
  kernel re-checks the capability and every index on each syscall. Own
  audit range `14000..15000`; decoders covered by the `lib/abi` fuzz
  harness.
- Seat observability is the System Information API (§16.6, never `/proc`):
  `IntrospectDomain::Seats` (served straight from the kernel seat
  registry), the `SEAT_LIST` query (id 12, `CAP_SYSINFO_HW`, audited)
  returning `SeatRecord`s, and the `sysinfo seats` view (Help updated in
  all locales).

Tests prove admin-gated switch/revoke with fail-closed topology
validation, unprivileged-requester denial before any state, fail-closed
old-owner access post-revoke, the audit events (including the evicted
identity), the introspection paging contract, and the manifest/AppInfo
pins. `docs/src/desktop/seat.md`, `docs/src/userland/seatmgr.md`, and the
kernel/sysinfod pages state the enforced behaviour.

### Stage D4 — present right derived from the live lease

The present right is derived from the live seat lease, not from
the framebuffer mapping:

- `display_acquire` returns the minted lease's generation (`>= 1`), so the
  client holds the `lib/abi` handle (`tairix_abi::seat::SeatLease`:
  seat id + owner task + generation; `SEAT_PRIMARY` names the boot seat).
- The check has one definition, `tairix_seat::SeatState::verify` (exact
  live owner-and-generation; the evicted owner's handle sees the distinct
  `SeatRevoked`, every other dead handle `NotOwner`), hosted kernel-side
  as `SeatRegistry::present_gate` — a `PresentGate` bound to one client's
  lease that re-reads the live lease under the registry lock on every
  call.
- The gate reaches a driver as the host seam
  `DriverHost::seat_gate() -> Option<&dyn SeatGate>` (default `None`; a
  seatless headless/bring-up host presents ungated, §17.3). Every display
  driver (`framebuffer`, `vesa`, `gpu_virtio`, `bcm2711_hvs`) consults it
  *first*, before any
  validation or surface access; a revoked client is refused with the new
  `DriverError::SeatRevoked` (14, → `Errno::SeatRevoked`) while its
  mapping persists. Arch-neutral; no board names in the gate.
- Proven by driver unit tests (refused present leaves the surface
  untouched, both hvs paths gated) and the aarch64 framebuffer QEMU
  vertical's seat phase on a real `SeatRegistry`: owner presents → revoke
  → evicted present refused with the surface intact → new foreground's
  fresh lease renders (generation monotonicity asserted).

Docs: `docs/src/desktop/seat.md`, `docs/src/drivers/display.md`, driver
READMEs, syscall table row 23 (`u64` lease generation).

### Stage D5 — per-console controlling owner + foreground handoff

Each terminal — a text console or a pty — carries a kernel-tracked
controlling (foreground) owner, enforced fail-closed with no `SIGTTIN`-style
signal race:

- `ForegroundOwnership` (`kernel/core/src/foreground.rs`) records
  `{owner, granter}` under an IRQ-safe lock the input filter reads, with the
  checked transitions `grant` (honoured only from an unowned terminal, the
  recorded granter, or the current owner delegating to its own child),
  `release` (granter/owner only; an unowned release is an idempotent no-op),
  and `clear_dead`, and `undo`, which puts back what one grant replaced
  unless the terminal has changed hands since. Each party is a
  `ProcessInstance` — process and instance — so a later holder of a dead
  party's number is a stranger. Each change of hands moves a generation and
  reports that it happened, so the terminal wakes its parked readers and its
  `Foreground` wait-set watchers.
- `stream_read`, `stream_input_mode` and a pty slave read share one gate:
  while an owner is recorded, any other task is refused with the typed
  `Errno::NotForeground` (errno 27) before any input is consumed or the
  discipline changes. A parked read asks the gate before every byte it takes,
  so a reader parked before a change of hands takes nothing after. An
  unowned terminal reads openly. No new capability: the authority is the
  inherited descriptor, the parent/child relation
  (`ProcessWait::authorise_child`), and the owner-checked transition.
- `console_foreground` (72) takes a live child of the caller, or the caller's
  own pid, which holds the terminal as its own; `spawn` makes the same grant
  to the child it admits under `SPAWN_FLAG_FOREGROUND`, before the child can
  run. Cooked-mode `^C`/`^Z` (SP9) reach a **job** — an owner the terminal was
  handed to — and never a process holding its own terminal, which reads those
  bytes. elsh holds its terminal from start-up, hands it to each foreground
  job as the job is spawned, and takes it back after, so at its prompt a
  background job reads nothing.
- `foreground_held` (139) answers whether the caller owns the terminal, and a
  `Foreground` wait-set member (kind 14) is an edge on the ownership
  generation, so a program draws on its terminal only while it holds the
  foreground and learns of every handover without asking on a timer.
- A vanished owner never wedges a terminal: the `exit` handler releases the
  exiting task's console ownership, and the gate clears an owner whose number
  no longer names its instance in the capability table (heal, never widen).

Kernel host tests prove two tasks on one console cannot both drain (the
refused reader consumes nothing), handoff transfers the drain right, a shell
holds its own console and takes it back, background reads and mode changes
fail closed on the console and the pty slave alike, the `Foreground` edge is
reported once per change of hands, bystander grant/clear steals are refused,
and both no-wedge paths (exit release, gate healing);
device-level transition tests back them. Docs: `docs/src/desktop/seat.md` (D5 section),
`docs/src/architecture/syscalls.md` (rows 13/21/72/139), the `lib/abi` /
`lib/rt` / `lib/abi-sys` rustdoc.

### Stage D6 — multi-seat / hotplug

The kernel seat registry hosts every seat on the machine, each
an independent `tairix_seat::SeatState` with its own lock, text sink, and
zeroing keyboard channel:

- The boot seat (`SEAT_PRIMARY`, id 0) always exists — text-only on a
  headless build. Every further seat is minted by discovery: a
  display-class node published through `hw_emit_node` creates one
  (`SeatRegistry::reserve_display` before the node is published, so a heap
  refusal fails the publish with `OutOfMemory` and publishes nothing) and
  its removal through
  `hw_remove_node` — the seam now reports every removed subtree node id —
  destroys it (`detach_display`), audited as `SEAT_CREATED` (4053) /
  `SEAT_DESTROYED` (4054) with the seat and node ids. No reboot, no
  parallel device list, no board coupling.
- The seat-addressed syscalls were generalised in place (§2.13):
  `display_acquire`/`display_release` take the seat id, and
  `key_inject`/`keyboard_read` name the seat first
  (`stream_read`-style), so a keyboard driver injects for the seat its
  device belongs to (the boot seat for a directly attached keyboard) and
  each seat's channel is drained only by its own owner. An unknown or
  destroyed seat fails closed `NotFound` on every path, including the
  present gate (which re-resolves the seat per call, so a hot-removed
  display kills a still-held lease's authority instantly). Seat ids are
  monotonic and never reused. `SEAT_LIST`/`IntrospectDomain::Seats` pages
  every seat by whole record, boot seat first.
- Proven by the aarch64 framebuffer QEMU vertical's multi-seat phase (two
  seats with independent owners and input routing, present under the
  hotplug seat's lease, detach → dead-seat present refused with the boot
  seat intact) and kernel host tests driving create/destroy through the
  real `hw_emit_node`/`hw_remove_node` handlers.

Docs: `docs/src/desktop/seat.md` (D6 section),
`docs/src/architecture/syscalls.md` (rows 22–25), the `lib/abi` /
`lib/rt` / `lib/abi-sys` rustdoc, and the regenerated C headers.

What D6 deliberately does **not** do: assigning *which input device*
feeds *which seat* beyond the boot seat's directly attached keyboard is
seat-topology policy for the seat manager, staged with the desktop
session work (`plans/PI.md` P11 / `plans/CAPABILITY_USE.md` CU6), not a kernel-side
default.

### Stage D7 — the display-client present path (the graphical session goes live)

D1–D6 made the seat an
enforced, revocable kernel object and derived the present right from the
live lease — but the only presenters so far are kernel-side fixtures. D7 is the
missing transport: a user-space window-manager session presenting
composited frames to a user-space display-driver process, zero-copy,
lease-gated end to end, fast enough for 4K video and games and reusable
by a future remote-control display service (the same protocol served by
a network sink instead of a scanout surface; latency, not architecture,
is the only difference).

**Design (binding).** The shape is deliberately DRM/Wayland-grade:

- **Zero-copy frames.** The driver allocates every frame as it is configured and
  grants it to the session (`plans/FIX-DISPLAY-ACCELERATION.md`), which maps each
  once, draws in the one the device does not read, and presents it by id — no
  frame bytes ever cross the IPC. The hot path (present) does no mapping and no
  allocation, and copies nothing but where a driver fills a linear surface: one
  whose device scans the frame where it lies writes no pixel.
- **Framebuffer memory policy is discovered, never guessed.** A linear
  framebuffer resource carries `WriteBack` for coherent RAM (QEMU `ramfb`)
  or `WriteCombine` for a CPU-written aperture. The kernel preserves that
  policy into the page-table mapping; unsupported WC fails closed. Each span is
  written there in one bulk transfer. Scanout y-wrap remains
  disabled unless a backend explicitly proves wrap or bounded-pan semantics;
  neither current `ramfb` nor the Pi mailbox does.
- **The lease is checked kernel-side, per present, with no oracle.** The
  service never trusts a claimed lease: it asks the kernel whether the
  *in-flight caller of its own endpoint* holds the live lease
  (`call_peer_seat`, below). Facts flow only about a task that already
  called you — the `call_peer_origin` trust shape — so seat ownership is
  never enumerable (`SEAT_LIST` stays `CAP_SYSINFO_HW`).
- **Sharing memory is an explicit, endpoint-directed capability act.**
  `shm_grant` lets a region's owner mint a map-grant **to the serving
  task of an endpoint it can already call** — never to a raw (recyclable)
  PID, so a grant cannot land on a reused task id. The handle value
  travels in-band; it is owner-checked at `shm_map`, so a bystander who
  learns the number holds nothing.
- **Input parks; nothing polls.** The session blocks on its wait-set —
  a new `SeatInput` member kind, woken by input delivery *and by
  revocation*, so a session that lost its seat wakes, observes the typed
  `SeatRevoked` on its next drain, and tears down instead of parking
  forever or scribbling on.
- **Input must never starve the session's other duties.** The session
  handles one woken source per wake, so its seat member sharing a set with
  the window endpoint, the child reaper and the service mailboxes only
  works because `waitset_wait` hands ready members out **in turn** (the
  registry's resume cursor, `docs/src/architecture/syscalls.md`). Under
  first-registered priority a hand on the mouse held the seat member ready
  continuously and nothing else in the set was ever served: applications
  blocked in a window call hung, exits went unreaped, and the queues peers
  post to filled until their sends failed `WouldBlock` — which the tray
  monitor then read as five publish failures and exited on.
- **A full-screen frame ring exceeds the single buddy block.** A shared
  region is backed by a *list* of buddy chunks (`SharedChunk`) mapped into
  one guard-bracketed contiguous virtual window, so the double buffer is
  bounded by RAM, not by the largest single block (`MAX_ORDER`). A kernel
  hold (`kernel_hold`) reaches such a region a chunk at a time through the
  direct map. This is what makes `desktop` come up on a real display rather
  than failing with `shared frame region refused`.

**Staged next — driver-owned, exported frame buffer (DMA-BUF).** The frame
ring is still *client-allocated* (`shm_create` + `shm_grant` up to the
service). The approved next tranche inverts this so the **display driver**
allocates/owns/exports the ring (VRAM when the card has its own memory, else a
system chunked region) and the compositor imports it — the DRM/dma-buf shape.
Design + slices are staged in `plans/FIX-DISPLAY-ACCELERATION.md` (a new IPC
"peer-grant" primitive, VRAM sub-window export, and the `display_ipc` protocol
inversion).

Sub-stages, each shipped complete (code + tests + docs, §7 gate green):

- **D7a — kernel surfaces.** All three surfaces are live with
  kernel host tests (grant/deny/revoked-window/readiness), `lib/rt`
  wrappers + marshal tests, `tairix_sys_*` stubs, regenerated C headers, and
  the `docs/src/architecture/syscalls.md` / `docs/src/desktop/seat.md`
  pages updated in the same change.
  - `WaitSourceKind::SeatInput` (wire value 3, `id` = seat id):
    owner-checked at `waitset_ctl` add (the caller must hold the seat's
    live lease; `NotFound`/`SeatNotOwner` otherwise). Ready when the
    seat's keyboard **or** pointer channel holds a record, or when the
    member's task no longer holds the live lease (revoke / release —
    wake-on-revoke makes the loss observable). Wake hooks ride the
    existing inject/deliver and revoke/release paths in the kernel seat
    registry; no new polling.
  - `shm_grant` (`abi-v1` 82): `shm_grant(region_id, endpoint_id)` →
    grant-handle. `CAP_SHM`-gated; the caller must own the region; the
    recipient is resolved as the live serving task of `endpoint_id` at
    grant time; fail-closed typed errnos; the mint is audit-logged with
    a stable event id.
  - `call_peer_seat` (`abi-v1` 83): `call_peer_seat(endpoint_id,
    seat_id)` → live lease generation. Valid only between `call_recv`
    and `call_reply` on an endpoint the caller serves (the
    `call_peer_origin` window); returns `SeatNotOwner` / `SeatRevoked` /
    `NotFound` fail-closed. No capability: the authority is serving the
    in-flight call, exactly as `call_peer_origin`.
- **D7b — the display service.**
  `lib/abi/src/display_ipc.rs` (the fixed-width, fail-closed,
  fuzzed protocol: `Query` → mode reply, `Configure { shm_handle,
  frame_count, frame geometry }`, `Present { frame_index, damage rect }`,
  `QueryStats` → the device's own `DisplayStats` (the one seatless
  operation: it describes the *device*, so it is gated on the caller's
  attested `CAP_SYSINFO_HW` and serves the Switchboard's graphics reading
  through `sysinfod`, `plans/NEW-SWITCHBOARD.md` Q3), every reserved tail
  zero-checked) and the reserved `DISPLAY_ENDPOINT`
  (`0x0D15_1001`, the system account's in `reserved_owner`; one endpoint — the service
  carries seat ids in-protocol, so a later multi-GPU broker is additive,
  not a v2); the shared `lib/abi::reply` status frame (hoisted from the
  seatmgr module, §2.2); the `lib/display` crate hosting **both** halves
  over injected seams so the protocol semantics have one definition
  (§2.2): the server engine (`DisplayServer`: decode → lease check via
  the `PeerFacts` seam over `call_peer_seat` on every request that acts for
  a seat, `Query` also from whoever the seat is given to → exact-mode
  validation → the driver-allocated frames granted to the configuring
  caller → `Display::present` by buffer id;
  the configure state is bound to the granting lease's *generation*, so a
  revoked or re-acquired seat must reconfigure before it can present; only
  the lease's end or a newer `Configure` releases it, D9) and the client
  (`DisplayClient` over a `DisplayTransport` seam; `RemoteDisplay`
  implements `tairix_display::Presenter` over its mappings of the granted
  frames, keeping each frame's outstanding damage as a disjoint, budgeted
  `Region`, so a frame it draws next is always current). A present names
  a whole frame's disjoint damage in one call, and each rectangle is
  copied at its own size, never as the box spanning them. The
  surface-discovery contract landed as `HwResourceKind::Framebuffer`
  (the FDT `simple-framebuffer` model normalised into the hardware tree,
  §18.1): a geometry-carrying, `CAP_MMIO_MAP`-gated scan-out window with
  a validated `framebuffer_mode` decode, the `sole_framebuffer` grant
  resolver, and `mmio_map` admission — plus the distinct
  `Errno::DeviceFault` (`DriverError::as_errno` now maps
  `DeviceFault`/`Busy` to `DeviceFault`/`WouldBlock`).
  **The framebuffer service process** hosts the engine: the
  linear-surface engine (`Framebuffer`/`FramebufferConfig`) lives in
  `lib/display` (`lib/display/src/framebuffer.rs`, tests in
  `lib/display/tests/framebuffer.rs`; the three framebuffer QEMU
  verticals drive it as legal non-driver consumers);
  `drivers/display/framebuffer` is the `Run` crate (build.rs
  `freestanding` cfg, the shared `lib/rt/Run.ld`, host stub — the
  `virtio_kbd` shape) plus its bind-table lib target, and its `main` is
  `RtDriverHost` grants → `service::open_surface` → `service::serve`: the
  one loop every display service runs (`lib/display::service`), holding
  the reserved `DISPLAY_ENDPOINT` bind under `CAP_IPC_BIND_PRIVILEGED`, an
  `RtPeerFacts` over `call_peer_seat`/`call_peer_origin`, an `RtClock` over
  `clock_get`, and an `RtShmMapper` over
  `shm_map` in a waitset-parked `DisplayServer::serve` loop
  (fail-loud reserved exit codes; never a busy poll). `shm_map`
  (`abi-v1` 41) reports the mapped region's byte length through a
  `len_out` user pointer — the kernel registry's own record, so a
  server (and the four shm-consuming driver programs, which now verify
  it before building their slices) sizes its view from the kernel's
  answer, never the granting task's claimed geometry. The service's
  image bundle + bind keys land with the D7d autoload world.
- **D7c — the desktop session binary.**
  `userland/gui/session` ships the `Run` program (`src/run.rs`, the
  login-crate lib+bin shape: `freestanding` build.rs cfg, the shared PIE
  `Run.ld`, host stub elsewhere) as the `desktop` **application** — its
  `AppInfo.toml` (kind `application`, the AW3/AW5/CU6-grown request pinned in
  the kernel registry tests) plants it in the system application store:
  `display_acquire(SEAT_PRIMARY)` → `DisplayClient` bring-up over
  `ipc_call` (query → checked frame arithmetic → `shm_create` double
  buffer → `shm_grant` to the display endpoint's serving task →
  configure) → `RemoteDisplay` over the session's own mapping → the live
  `SeatEventReader`s over `tairix_rt::pointer_read`/`keyboard_read`
  drained after each `SeatInput` wake → `DesktopShell` pump → composite →
  present with damage. `DeviceInputSource` receives the screen `Rect`
  from the queried mode; the desktop layer carries the pinboard — the
  user's wallpaper, or the backdrop colour their settings name, with
  their `Desktop` folder's icons over it (`plans/PINBOARD.md`). Loss of
  the seat (typed
  `SeatRevoked`/`SeatNotOwner` on any drain or present) tears the
  session down fail-loud — reason on `stderr`, reserved exit codes
  90–97, owner-checked `display_release` on every exit path — never a
  spin or a blind repaint. The bundle's image planting and spawn ride
  D7d.
- **D7d — end to end.** The autoload QEMU vertical world
  is a *display* world: the aarch64 boot publishes the ramfb scan-out
  surface as a boot display node (a `HwResourceKind::Framebuffer` grant
  + `simple-framebuffer` match key), the signed framebuffer-service
  bundle is discovered in the on-volume store and spawned onto that
  node's grants, and the vertical proves — with the whole dialogue typed
  at the seat keyboard, since the video console is the only console —
  the typed passphrase unlocking the root, both per-kind
  `INPUT_DELIVERED` witnesses from the autoloaded user-space input
  drivers, and the service's `DISPLAY_ENDPOINT` bind under
  `CAP_IPC_BIND_PRIVILEGED`. Landed with the first stage: the drvrt host
  maps `Framebuffer` grants; the per-task MMIO/shared window ceilings
  are the reserved 1 GiB spans with lazily grown, fail-closed
  bookkeeping; and fixture build scripts register the inner build's
  dep-info (`tests/integration/harness` `dep_info`).
  **D7d-2 (the desktop launch) guarantees:**
  - The desktop is the desktop session **component**
    (`userland/gui/session`, bundle `desktop.app` in `/System/Components`):
    a graphical login spawns it by its one path, and no typed word runs it.
  - Session selection is system policy, never a per-login prompt: login
    starts the desktop when `os.loginType` is `graphical` (`lib/sysconfig`,
    the default) *and* the per-round probe holds — a
    read-only `fs_open` of `DESKTOP_RUN_PATH`
    (`tairix_abi`, the one spelling of
    `/System/Components/desktop.app/Run`) plus one `Query` `ipc_call` to the
    reserved `DISPLAY_ENDPOINT` (any well-formed reply proves a
    privileged-bound service; `NotFound` proves none); a configured
    graphical default that cannot start degrades to text, never an
    error. A graphical login spawns the D7c session as the
    authenticated user (`session_program`). Login's manifest gained
    `CAP_FS_ACCESS` for exactly that probe (AppInfo + kernel pin in
    lockstep).
  - The CU6 ceiling slice: `SESSION_BASELINE` carries the
    graphical-session class (`CAP_DISPLAY`/`CAP_INPUT_READ`/`CAP_SHM`),
    so `desktop.app`'s manifest survives the `manifest ∩ ceiling`
    intersection for every interactive account; the shell's manifest was
    decoupled to its own exercised set (`SHELL_MANIFEST`) so the wider
    baseline never widens elsh.
  - The display service's engine latches `has_presented()` and the `Run`
    binary emits the one-shot `FIRST_PRESENT` record (`EventId` 15001,
    range `15000..16000` in the driver crate's lib target, message
    shared with every consumer; manifest += `CAP_LOG_EMIT` at both plant
    sites) after the first successful client present — off the hot path.
  - The vertical chooses the fixture account at the graphical login screen
    and types its password (a second marker-gated typed-keys step keyed on
    the screen's own readiness record; the dialogue is compile-time-pinned
    to the fixture credentials), and the
    runner keys **both** a QEMU-monitor screendump and the mouse
    injection on the `FIRST_PRESENT` marker, ordered present → fully
    parsed dump → pointer → `kind=pointer` witness → PASS, then proves
    the composited frame reached scan-out by **recomputing the desktop's
    own wallpaper on the host** — the shipped default master through the
    same decode, placement and resampling code the guest runs — and
    requiring exact equality at sampled points clear of the taskbar,
    the pointer, the icon column and any served window
    (`plans/PINBOARD.md`). Nothing is asserted from a literal colour:
    a boot console, a blank frame, or a wrong fit or scale all differ
    and are refused (`tools/qemu` grew the typed-keys script, the
    verified `Screendump` step, and the fail-closed PPM decoder
    `screendump::parse_ppm`; an unverified requested dump fails the run
    even on a guest PASS).
  `plans/PI.md` P10's final step rides this landing.

**Explicitly not in D7:** a GPU/3D or video-decode pipeline (the
protocol's damage + direct-scanout shape is designed so those extend it
in place); a network display service (same protocol, later plan); the
input-device→seat topology policy (CU6 / `plans/PI.md` P11).

### Stage D8 — the surface handover: who paints the seat's pixels

D4 derived the *display client's* present right from the live lease, but the
kernel's own framebuffer text console was not under the same rule: it painted
the scan-out surface whenever `stream_write` reached it, gated only by "was a
video console discovered at boot". Two presenters wrote one surface with no
arbitration, and three defects followed.

1. **Text lands on the composited frame.** A diagnostic the desktop (or any
   program holding the launching terminal's inherited `stderr`) writes is
   parsed by the kernel console and blitted straight over the desktop's
   pixels. The desktop owns the seat; the text console must not draw on it.
2. **A dead owner keeps the seat forever.** `reclaim_task_resources` releases a
   dying task's IRQ lines, endpoints, ports, shared memory, wait-sets and
   console foreground ownership, but **not** its seat lease. A killed,
   faulted, or force-quit desktop leaves the seat `Held` by a task that no
   longer exists: input keeps routing to a dead channel, every later
   `display_acquire` is refused `SeatBusy`, and the last composited frame is
   frozen on screen with no way back to text. The user is never returned to
   the terminal they started from.
3. **A lease end leaves the outgoing owner's keystrokes in the channel.**
   `SeatRegistry::release` / `revoke` zero only the records a consumer
   *drains*; undrained ones survive the lease. The next acquirer's first
   `keyboard_read` therefore returns keys typed into the previous session — a
   cross-principal input leak, and exactly the material (a passphrase typed at
   a lock screen before the desktop was killed) the zero-on-free rule exists
   for.

**The rule.** A seat's lease already answers *both* halves of the foreground
question, and `tairix_seat::Route` is that one answer: `Text(idx)` means the
seat's input drains to console `idx` **and** console `idx` owns the seat's
display surface; `Desktop(owner)` means the owner takes both. Nothing is added
to the seat model — the output side simply starts reading the decision that was
always there. The kernel's framebuffer console belongs to the **boot seat**
(`SEAT_PRIMARY`), because the surface it paints is the one the arch port brought
up at boot; a hotplug seat's display carries no kernel text console, so a
desktop that takes a second head leaves the primary console painting its own
screen — the right multi-head answer, for free.

**Retained, not discarded.** Text written to a console while a graphical
session holds the screen is never lost. TAIRiX keeps interpreting them into the console's retained cell grid
and paints nothing, so taking the surface back repaints the whole screen
*including everything written while it was away*. The user comes back to their
shell exactly as they left it, with the desktop's diagnostics printed beneath —
which is precisely what the reporter asked for, and what `stdout`/`stderr`
being descriptors rather than devices (§20) already promises.

- **`lib/fbcon`** — the engine owns whether it paints, since it is the thing
  that paints, and every port then shares one definition (§2.21).
  `TextConsole` carries a three-valued `Surface`: `Hidden` gives the surface
  up, `Shown` takes it back and repaints (surface fill → full-grid flush →
  cursor), and `Blank` clears it and leaves it cleared for a hand-over between
  two graphical presenters. `show(pixels)` is **idempotent**, so it serves the
  lease-end transition and the panic break-through alike. While hidden, a
  write updates the grid and performs **zero** pixel accesses; while blank, a
  write is what takes the surface back — whole, from the retained grid, once no
  presenter is on its way (D14) — so a
  hand-over can never silence the console, only quieten it. The model/pixel
  split this needs is a correctness
  fix in its own right: `Screen::apply` loses its `pixels` argument (its only
  pixel user was the alternate-screen clear), and the whole-surface fill that
  blanks the margins outside the cell grid becomes `Screen::fill_surface`,
  called by `clear` and `show` — the two moments a margin can be stale (a free
  function, since it touches only pixels).
- **`kernel/core/src/console.rs`** — `ConsoleWrite` has three defaulted
  methods: `set_surface(surface)` for the lease handover, `await_presenter(coming)`
  for whom a cleared screen waits (D14), and `reclaim_surface()` for the panic path.
  The first and the last differ in what they do
  when the surface is contended — the handover **waits**, because a skipped
  hide would leave the console painting over the session's frame; the panic
  **gives up**, because the panicking CPU may itself be inside the renderer — and
  what the panic takes is taken for good, since a CPU still running may be halfway
  through a handover. A byte-stream console shares no surface with anything, so the
  defaults do nothing and serial output is never suppressed.
- **Text taking a cleared screen back ends the handover.** The framebuffer console
  says so as it happens (`FramebufferConsole::on_taken_back`), the seat's lease moves
  to its text phase (`SeatRegistry::text_took_screen`), and everyone who follows it
  acts: `DisplayServer` has a display that was told to show nothing show the console
  again, the audio room opens, and a login on the text console is at the machine. A
  display that is told once per lease would stay black over a text login for good; the
  `text-return-qemu-aarch64` vertical logs out of a desktop started from a shell on a
  virtio GPU, whose console only its driver can show, and reads the prompt off the
  screen.
- **`kernel/core/src/seat.rs`** — the registry drives the transition, so it
  cannot be forgotten at a call site. It gains the installed console list
  (`with_consoles`, defaulting to the existing `NO_CONSOLES`, so no non-boot
  construction changes) and applies the boot seat's `Route` to those consoles
  **under the seat's state lock**, so two concurrent transitions cannot apply a
  stale decision. The port's render lock is a leaf — nothing it guards takes
  another lock — so the nesting cannot deadlock.
- **The release states what the screen becomes.** A lease does not always end
  because the user is going back to text — the greeter releases so a desktop
  can start, and a desktop releases so the login screen can come back — and
  only the releasing owner knows which. `display_release` therefore takes a
  second argument, `tairix_abi::seat::ReleaseSurface`: `Text` repaints the
  retained grid, `Handover` clears the screen and holds it cleared so the gap
  shows neither the outgoing session's pixels nor a stale text screen. An
  unrecognised value is refused `OutOfRange` before any state is touched. The
  disposition binds only a *clean, owner-initiated* release: `seat_revoke` and
  the task-exit reclaim always restore the text console, so a presenter that is
  evicted or dies leaves no dark machine, and the blank self-heals
  once a **program** has written to the console and nobody is on their way to the
  seat (D14). A kernel
  *diagnostic* does not reclaim a cleared surface: on a shippable image the
  diagnostic sink renders onto that same framebuffer, so a routine record
  logged in the gap — the login authority's `SESSION_ENDED` — would replay
  the whole retained boot log between two graphical sessions. The record
  still advances the retained grid and reaches its log; it simply has no
  claim on a screen promised to an incoming presenter, where a text login or
  a stated failure plainly does (`lib/fbcon`).
- **Task-exit reclaim** — `release_owned_by(owner, audit)` releases every lease
  the dying task holds, clears a stale `Revoked { evicted }` marker naming it
  (so a later task cannot inherit its eviction), purges the seat's input
  channels, hands the surface back to the text console, wakes the `SeatInput`
  waiters, and emits one `SEAT_LEASE_RECLAIMED` record per seat.
  `reclaim_task_resources` calls it beside the console-foreground release it
  already performs, so *every* death — clean `exit`, fault kill, signal kill —
  returns the screen and the keyboard through one path.
- **Channel purge** — `InputChannel::purge` zeroes the whole ring. It runs at
  every lease **end** (the zero-on-free obligation for memory that held a
  keystroke) *and* at every **acquire** (fail-closed: an incoming owner can
  never read a record it did not produce, whatever path ended the last lease).
- **Panic break-through** — on a port whose log sink renders to the framebuffer
  (the aarch64 `SerialSink` does, on a release build with a live surface) a
  kernel oops would otherwise land in a hidden console's retained screen while
  the user stares at a frozen frame. `PanicContext` carries the console list
  (`with_consoles`, defaulting to `NO_CONSOLES`) and `panic_dump` reclaims the
  surface before it emits anything, ahead of the re-entrancy guard so a nested
  panic's terse record is visible too.

**Not in D8:** a user-facing VT switch key (the `CAP_SEAT_ADMIN` `seat_switch`
mechanism is already D3's; binding a chord to it is a seat-manager policy
question), and console scrollback.

### Stage D9 — the display's power follows its configuration

What it guarantees:

- **One power request.** `DisplayRequest::SetPower { seat_id, power }`
  (`OP_SET_POWER`, `DisplayPower::{On, Off}`) is lease-gated like every seat
  request and answered by `Display::set_power`, whose default refuses
  `Unsupported`. The session sends it when the screensaver's display-off wait
  runs out and again at the first input; a display with no power control is
  kept black and still by the session instead.
- **A power-down never outlives its configuration.** `DisplayServer` tracks
  `Power::{Unverified, On, Off}`. Its one release path — the lease that
  configured it ended, or a newer owner configured — switches a dark display
  back on, and a freshly started service's first configuration switches it on
  whatever an earlier instance left.
- **A refused request changes nothing.** A malformed request, a caller
  without the lease, or a seat nobody configured is answered with a typed
  refusal and leaves the configuration standing, so no process can
  unconfigure the display by sending something it will be refused.
- **The service learns a lease ended from the kernel.** `NoticeTopic::
  DisplayLease` carries the boot seat's lease word (`tairix_abi::seat::
  DisplayLease`: four times the generation, plus the lease's phase), rendered from
  the seat registry at every acquire, release, revocation, dead owner's reclaim and
  handover ended without a lease. Only the process bound to the reserved
  `DISPLAY_ENDPOINT` may read or subscribe to it, since the same history is
  `SEAT_LIST`'s under `CAP_SYSINFO_HW` (`plans/NOTICE.md`).
- **One service loop.** `lib/display::service` (feature `service`) is the
  bring-up, park and serve loop both display services run, so the lease
  handling cannot differ between drivers; a driver's `main` is its surface.
- **The Pi's power switch.** On a Pi 4 the boot console belongs to the
  display engine's node (`ConsoleHost`), so the native engine
  (`drivers/display/bcm2711_hvs`) serves the seat's display and powers its
  outputs down itself (`plans/SOUND.md` §Native HDMI on the Pi 4); no
  firmware blank is involved.
- **The console leaves the firmware's memory first.** A display engine that
  takes the screen over from the firmware has the kernel host its
  framebuffer console on a block the kernel owns below the engine's DMA
  reach (`console_adopt`) before it tells the firmware the display is the
  ARM's, because the firmware may then take its own framebuffer back. The move
  waits until the boot has handed console 0 to `login`: the takeover's mode
  set blanks a sink while it re-locks, and must not land under the Supervisor
  window or a passphrase prompt. The
  console repaints there from its retained screen in whatever disposition it
  held; the block is the console's for the kernel's life, so a restarted
  engine is answered the same one.

## 6. Tests, docs, and gate (binding)

- Every stage: unit tests in-crate, integration/QEMU verticals where hardware
  is emulable, rustdoc on all public items, the `docs/src/desktop/seat.md`
  page kept current in the same change (`AGENTS.md` §2.8, §13).
- Coverage: `lib/seat`, and the `kernel/core` seat/ownership paths, meet the
  kernel targets (§7). `kernel/sec`/`kernel/ipc`-class ≥ 95% where the new
  capability check lives.
- Fuzz the new ABI decoders and the `seat_*` syscalls (`AGENTS.md` §19.6).
- Definition of done per stage is the whole-project gate (§7): `cargo fmt
  --all`, `cargo xtask ci` (once), `cargo xtask fuzz --secs 5`, and the
  `tools/ci/soak.sh both --secs 20` developer soak — all green, output quoted.

## 7. What this plan explicitly does *not* do

- It does **not** add a `/dev`, `/sys`, or a VT device file — seats are
  objects reached through the capability-gated ABI + System Information API,
  never a virtual filesystem (`AGENTS.md` §16.1).
- It does **not** move display policy into the kernel beyond ownership
  arbitration: rendering, theming, and window management stay in
  `userland/gui/*` (microkernel-leaning, §4; optional desktop, §17.3).
- It does **not** introduce any capability beyond the single `CAP_SEAT_ADMIN`,
  and that only alongside its holder and enforcement point (§5.2).
- It does **not** read scan-out back: a screen capture is composed afresh by
  the session's compositor (`plans/CAPTURE.md` CP5), so no display request
  returns pixels.
