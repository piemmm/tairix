# APPWIN.md — Default apps go live: real channels + WM-presented windows

This is the staged build plan for the Stage 7 remainder that wires the two
default apps — the filesystem browser (`userland/apps/files`) and the
terminal emulator (`userland/apps/terminal`) — to **live** data channels and
to windows presented by the compositing desktop session. It is **binding
under `AGENTS.md`** — read `AGENTS.md`, `PLAN.md` Stage 7,
`plans/DISPLAY.md` (the seat/display model this builds on), and
`plans/CAPABILITY_USE.md` (CU6, whose picker-issued one-shot descriptors
ride this work) first; every rule in all of them applies here without
exception.

## 0. Scope and decisions (binding for this plan)

- **Apps are their own processes, never session plug-ins.** Each default
  app ships as its own self-contained `.app` bundle with its own `AppInfo`
  manifest and `Run` binary (`AGENTS.md` §16.5), spawned through the
  ordinary load gate and holding **only** its own manifest ∩ ceiling set:
  the files app requests `CAP_FS_ACCESS` (its directory reads are ordinary
  §5.3-checked VFS calls under its own identity), the terminal requests
  `CAP_PROC_SPAWN` (it spawns the user's shell over pipes). The desktop
  session's manifest stays exactly the D7 graphical class
  (`CAP_DISPLAY`/`CAP_INPUT_READ`/`CAP_SHM`) — hosting the apps in the
  session process would demand widening it with filesystem and spawn
  authority, the opposite of the CU6 sizing rule, and would make the CU6
  picker model (a one-shot descriptor handed *across* a process boundary)
  meaningless. This decision is final for this plan.
- **The window channel reuses the D7 surfaces; kernel additions are
  in-place evolutions only.** An app's window content travels zero-copy:
  the app `shm_create`s its window surface and `shm_grant`s it to the
  session (endpoint-directed, exactly the D7c client pattern), and a
  fixed-width, versioned, fuzzed `lib/abi` window protocol (the
  `display_ipc` discipline: bounded decode, fail closed, reply status
  frames) carries create/present-with-damage/close requests to a
  session-served endpoint. Input travels the other way over the same
  channel — the session routes the focused window's keyboard/pointer
  events to its owning app, and an app with no pending event **parks**
  (never polls, §2.23). The exact request/event vocabulary is fixed in
  AW2 when the engine lands, not speculated here (§2.3/§2.4).
- **The stream/pipe wait source (AW4).** `WaitSourceKind::Stream` (wire
  value 5, added in place — abi-v1 is not frozen, §2.13, in the stage that
  consumed it): `id` names a pipe read end of the caller's **own** open
  table, owner- and descriptor-checked at member add (every refusal the
  same oracle-free `NotFound`), ready — as a non-consuming, per-scan
  re-resolved peek — on buffered bytes or end-of-stream, woken by the
  pipe layer's existing write/close wakes (`STREAM_WAITQ`, joined under the
  readable-side key of each `Stream` member's own ring, so another stream's
  traffic never reaches the waiter). Conformance-tested like the D7a
  members, plus `PipeEnd::readable` / registry-peek unit tests (the peek
  borrows in place, so scanning many members neither clones an end nor
  touches a stream's live-end counts).
- **The mailbox-room wait source (AW4).** `WaitSourceKind::PortRoom` (wire
  value 10, added in place in the stage that consumed it) is the **send**
  side of the same discipline: `id` names a port the caller may post to,
  admitted by the *send*-authority check `ipc_send` applies (the caller is
  a sender, not the binder, so the `Port` kind's owner check does not
  fit), refusing the same oracle-free `NotFound`. It is ready when a send of
  the port's largest message would be admitted — the sender's own lane below
  the port's per-sender depth, and all it holds within its limit with that
  message; port gone; or send authority lost —
  as a non-consuming, **level-triggered** peek: the
  member is armed *after* a send was refused, so an edge on the occupancy
  falling would already have passed if the receiver drained in between and
  the sender would park forever. The wake is targeted (a port records each
  task parked for its room with the sender it waits as; a committed
  `ipc_recv` names those waiting as the sender it took from, and a teardown
  or an admission every task waiting at that port; one short of budget waits
  on the kernel's budget queue under its process, which any release of that
  process's charges wakes), and only sets holding a
  `PortRoom` member join the queue. It is what lets a sender hold an event the
  receiver must not lose — a window resize, a picker conclusion — instead
  of dropping it or polling for capacity (the desktop's app-ward
  hold-back, `plans/OPEN-DEFECTS.md` D35).
- **Fail closed, no ambient authority** (§5.4, §4): the session accepts a
  window request only from the task the shm grant and the protocol
  identify; a refused or malformed request is a typed reply, never a
  partial window; a closed/killed app's windows are torn down by the
  session, never leaked. Every security-relevant refusal is logged with a
  stable event id (§19.4).
- **Headless stays first-class** (§17.3): everything here lives in
  `userland/gui/*`, `userland/apps/*`, and `lib/*`; no non-GUI crate
  gains a GUI edge, and a headless image simply ships no desktop session.
- **No dialog is drawn inside the window it serves.** Every dialog, form,
  sheet, question and progress display an application shows is a window of its
  own: an alert (AW8), or an owned dialog window that the application draws
  and the desktop frames, places, titles with its attested name, and holds
  modal over its owner when asked. An application painting a modal panel,
  veil or sheet over its own window's content is forbidden. Such a panel is
  clipped to the window, cannot be moved or raised, and makes every
  application re-implement modality. None remains: TextEdit's Go to line,
  Paint's forms and each file operation's progress are dialog windows
  (`docs/src/desktop/wm.md`), and the shared
  controls offer no way to place a dialog over an application's own content.
- **Alerts and dialog windows size to their content.** The width is set by a
  readable measure and the button row; the height is exactly what the
  content needs, capped at the screen's, past which the text scrolls. No
  fixed aspect ratio applies, and nothing within the protocol's bounds is
  elided (`docs/src/desktop/wm.md`).
- **Not in this plan:** the input-device→seat topology policy
  (`plans/PI.md` P11 / the seat manager), and the GUI widget vocabulary
  (`plans/GUI-CONTROLS-DESIGN.md`).

## 1. Stages

### AW1 — the live directory channel plumbing `[x]`

The shape-neutral data plumbing both the files app's future `Run` binary
and today's `ls` share, landed with today's consumers so nothing is
speculative:

- `tairix_abi::fs::DirEntries` — the **one** whole-stream walker over the
  `fs_readdir` byte stream: a fused iterator yielding each decoded
  `DirEntry` and surfacing the first decode error as a terminal
  `Err` (the caller refuses the whole listing, never a partial one).
  Unit-tested beside the codec; the `fuzz_decode` harness walks arbitrary
  streams (termination, fail-closed refusal, no panic).
- `lib/rt` carries the shared directory-read call: `read_batches` (the pure
  batch loop over `fs_readdir`, host-tested with closures) behind
  `Dir::read_all` and `read_dir_all(path)`. Every tool's listing is built on
  it — one definition.
- `userland/apps/files::vfs` — the production `DirectorySource` engine:
  `absolute_path` (root-first components → a bounded, validated absolute
  path; refuses an empty/`/`-bearing/NUL-bearing component or a path over
  `FS_PATH_MAX` before any syscall), `entries_from_dir_stream` (the
  `DirEntries` walk mapped onto the browser's `Entry` vocabulary, whole
  listing refused on any bad record), and `VfsDirectorySource<F>` — the
  composition over an injected `fetch(path) -> stream` primitive, so the
  engine is host-proven end to end (a `Browser` navigating an in-memory
  tree of *encoded* `DirEntry` streams). The freestanding fetcher is one
  line (`tairix_rt::read_dir_all`) and lands wired inside the files `Run`
  binary in AW3, exactly as staged consumers landed for the encrypted-swap
  layer and the SP11 stack spans.

### AW2 — the window protocol + engine `[x]`

- `tairix_abi::window_ipc` — the fixed-width, versioned, fail-closed
  vocabulary: `WindowRequest` (`Create` with the granted shm surface, the
  app's event endpoint — reserved endpoints refused — geometry, and a
  bounded control-character-free `WindowTitle`; `Present` by frame index
  + non-empty damage; `Close`), the window ids the app names from the range
  its `Connect` was given (`plans/FIX-DESKTOP.md` DESK-28), and the app-ward
  `WindowEvent`s
  (`Focus`, `Key` embedding the one `KeyInput` codec, window-local
  `Pointer`, `CloseRequested`, `RedrawRequested`). `WINDOW_ENDPOINT`
  (`0x5749_1001`) is the seat's in `reserved_owner`; the decoders are
  enrolled in `fuzz_decode`.
- **The icon-bar declaration** (`plans/NEW-TASKBAR.md` T7) is the one
  *caller-scoped* request on this channel: `WindowRequest::SetAppBar(AppBar)`
  names no window, because an application's presence on the desktop's icon
  bar belongs to the process rather than to any one of its windows. It
  carries the event route, whether the application handles its slot's primary
  click, and a bounded `AppMenu` (≤ 32 rows a plate, ≤ 64 in all, ≤ 4 plates
  deep, ≤ 36 label bytes, a session-rendered `Info` row), and it is
  idempotent-replace. Its
  two answers — `WindowEvent::AppBarDefault` and
  `AppBarMenu { item, revision }` — are
  likewise **application-scoped**, which is why `WindowEvent::window_id()`
  returns `Option<u64>` and why `WindowServer` has two delivery paths that
  each refuse the other's events: `deliver_app_event` addresses a bar event
  through the route the *declaration* recorded, never anything the event
  carries. `WindowHost::app_bar_declared` defaults to **refuse**
  (`Errno::NotSupported`), so a host that composes no icon bar fails closed.
- `lib/window` — both halves over injected seams (the `lib/display`
  precedent): `WindowServer` (decode → `CallerIdentity` attestation
  (`call_peer_origin`) → owner/bounds validation → the `WindowHost`
  compositor bridge; windows keyed to the owner's `ProcId`, `NotFound`
  for any window the caller does not own — `SetTitle` included, so an app
  can retitle only its own window and the attested `ProcId` reaches
  `window_opened` as the sole source of a window's identity icon —
  map-once regions via the
  shared `tairix_display::ShmMapper`, per-client frame-byte budget,
  `client_exited` teardown, `deliver_event` app-ward routing validated
  against the live window) and `WindowClient`/`WindowEvents` (typed
  calls over `WindowTransport`; a read — never a poll — over the mailbox
  seam, `EventDrain` for the drain and `EventSource` where the source also
  parks). Host-proven against an in-process loopback; no kernel change.
- **The redraw handshake.** The session may release a window's retained
  content to reclaim memory (`docs/src/desktop/wm.md`, "Releasable window
  content"), which costs the app nothing but leaves the window blank
  until a *full-window* present arrives — a present carries only a damage
  rectangle, so a re-established surface starts transparent.
  `RedrawRequested` is that ask. `lib/window` answers it for the app:
  `WindowClient` records each window's last presented frame index and
  current extent and `WindowEvents::wait` re-presents that frame with
  full-window damage before returning the event, so an app inherits the
  handshake by using the client library and an app that wants genuinely
  fresh pixels still sees the event. A window that has never presented
  has nothing to re-send. An app that decodes its mailbox directly rather
  than through `WindowEvents` gets no auto-answer and repaints itself
  (the terminal and the Switchboard panel do); an app that ignores the
  event simply shows a blank window until it next presents.

### AW3 — session window server + the files app goes live `[x]`

Done. What now holds:

- The desktop session binds `WINDOW_ENDPOINT` authorised by its live,
  kernel-attested seat lease (no privileged-bind capability, no ceiling
  widening) and serves it from its wait-set loop via the `ShellWindowHost`
  bridge into `DesktopShell` (`userland/gui/session/src/windows.rs` +
  `run.rs`): served windows are composited, taskbar-tasked, and focused
  like native windows; app-ward `Focus`/`Pointer`/`Key` events flow over
  the AW2 `EventSink` (`ipc_send`), and a kernel-reclaimed event port
  (dead app) tears the owner's windows down. The loop dispatches on the
  woken member's token — `call_recv` blocks when nothing is pending, so a
  seat wake never touches the window endpoint (the wedge the first
  end-to-end run exposed); readiness is a non-consuming peek, so pending
  members re-report on the next wait.
- **A served window is shown when its client first presents into it.** Its
  pixels are the application's, so between the create and the first present
  the session has nothing of the application's to put on screen: the window
  opens **off screen and holding no pixels**
  (`Compositor::add_unpresented_window` / `DesktopShell::open_unpresented_window`),
  and `window_presented` maps it (`DesktopShell::map_window` — show, raise,
  focus) on the never-presented → painted transition, before the frame is
  composed, so the `WINDOW_SHOWN` witness still follows pixels the display
  took. The taskbar entry is added at open, so an application that is slow to
  render is listed and reachable while it gets ready. `WindowRecord`'s
  `FirstFrame::Unpresented` is distinct from `Awaited` for exactly this
  reason: `Awaited` is an *already-mapped* window whose pixels memory pressure
  took back, and a present must never un-minimise a window the user put away.
  There is no opening fill for a top-level window; a popup keeps one, because
  it is placed on its parent and shown at once by the user's own gesture.
- A served window is declared **app-presented** to the compositor when it
  opens, which is what makes its content pixels releasable under memory
  pressure; the windows the session paints itself (bar, lock screen,
  picker, confirmation prompt) never are, because no client would answer
  their redraw. The memory-pressure member of the same wait set drives
  the release: the woken branch trims the desktop's caches, runs the
  content ladder, then drains `Compositor::pending_redraws` and delivers
  `RedrawRequested` to each released window's owner through the existing
  served-window id mapping — the same route every other app-ward event
  takes, with no second table. The drain also runs after a window becomes
  visible again, so a restored window that lost its pixels is asked for
  them at once.
- `userland/apps/files` ships its `Run` binary + signed `AppInfo`
  (`CAP_FS_ACCESS` only) inside the bundle: `VfsDirectorySource` over
  `tairix_rt::read_dir_all`, rendering through the shared theme, window
  create/present over the AW2 client, parked event wait, redraw on
  focus/theme-relevant events, clean exit on `CloseRequested`. The
  file manager is an autostarted core desktop component (spawning at
  bring-up via `spawn_files`); its first window is opened by the session
  at desktop reveal
  (`tairix_desktop_session::config` — the one production configuration
  the QEMU harness also imports for its click coordinates).
- The autoload QEMU vertical drives the full click-through with injected
  pointer buttons (`tools/qemu` ordered `PointerStep` script + ordered
  marker-gated screendumps): the reveal → served-window clicks →
  the Library popup's terminal launch (`plans/NEW-TASKBAR.md` T5), with
  two host-verified screendumps (the desktop;
  the served window at the cascade origin). All
  gates are kernel-attested serial records (the window endpoint's first
  `CallReplied`, `MessageDelivered` counts per the interaction contract in
  the test crate's lib target); the guest PASS rides the AW4 tail below,
  so the run cannot pass without the whole chain. Uncovered and fixed
  along the way: the session's blocking-recv
  loop wedge (above) and the virtio-input event queue's 8-descriptor
  ceiling silently dropping bursts under a saturated CPU (now the
  device's full 64, `lib/virtio_input`).
- Every coordinate the vertical uses is the desktop's own: a served
  window's footprint is the shared cascade origin — its **outer**
  top-left — with the app's client surface grown by the furniture band
  the window manager reserves (`WindowFrame::insets`, the same frame the
  compositor decorates with), and each app declares its own sizing once
  (`WIN_SIZING`, beside its window size; the terminal, whose floor is a
  runtime font measurement, derives `WIN_RESIZABLE` from that one
  declaration) because resizability sizes the band.
  `served_window_layout` returns both rectangles, so a
  screendump assertion measures the whole window while a click is
  measured inside the *client* and therefore reaches the application
  rather than the title bar above it.

### AW4 — the terminal goes live `[x]`

Done. What now holds:

- `WaitSourceKind::Stream` (see §0): the kernel wait-set wakes a parked
  owner on its own pipe read end's buffered bytes or end-of-stream.
- `tairix_terminal::spawned` — the production `ShellSource`, host-tested
  over injected closures: `shell_wires` (the one attach-block layout —
  child stdin from the keystroke pipe, stdout *and* stderr onto the one
  output pipe, fd 3 closed; canonical under `SpawnAttach::parse`) and
  `PipeShellSource` (one bounded chunk per wake, end-of-stream surfaced
  as the typed "shell exited" refusal, short-write resume, wedged-channel
  fail-closed). The `Run` binary supplies `pipe_create` ×2,
  `spawn_attached` of `tairix_users::policy::DEFAULT_SHELL` (with `TERM`
  exported and the child-side ends closed after the spawn), and
  `fs_read`/`fs_write` under the seam.
- `userland/apps/terminal` ships its `Run` bundle (signed `AppInfo`:
  `CAP_CONSOLE_WRITE` + `CAP_PROC_SPAWN` + `CAP_SHM`, 13-locale `Help/`):
  the 80×24 grid presented over the AW2 client, parked on one wait-set
  (window-event `Port`, shell-output `Stream`, shell `Child`), token
  dispatch, `lib/keymap`-encoded key presses, shell output pumped at parse
  speed and presented once the desktop has answered the window's last frame
  (`plans/FIX-DESKTOP.md` DESK-25), clean teardown on end-of-stream / child
  exit / close. The
  program-library popup's terminal entry spawns it
  (`plans/NEW-TASKBAR.md` T5); the app event-mailbox
  naming rule is `tairix_abi::window_ipc::event_endpoint_for` (one
  definition, beside the other pid-derived endpoints, which the
  allocator-free verticals read too), and the cascade placement is
  `tairix_desktop_session::windows::cascade_origin_for` (shared with the
  vertical's click script).
- The autoload QEMU vertical drives the AW4 tail after the AW3
  click-through: the Library button → the popup's terminal entry
  (`plans/NEW-TASKBAR.md` T5), the terminal-window click gated on the
  third window-frame map (the terminal's create — map counts track
  window creation, never repaints), `true` + Enter typed at the seat
  keyboard gated on the
  click's deliveries, and guest PASS latching a kernel `ProcessSpawned`
  record observed at/after the Enter press's delivery count — the only
  spawn possible then is the shell executing the typed command, so PASS
  proves the whole keyboard → session → terminal → pipe → shell → spawn
  round trip (the interaction contract lives in the test crate's lib
  target).

### AW5 — CU6 picker-issued one-shot descriptors `[x]`

Done (code + host coverage). What now holds:

- **Kernel one-shot delegation** (`fd_grant` 90 / `fd_redeem` 91,
  in-place `abi-v1` additions): `fd_grant(fd, write_ceiling, recipient,
  len, flags)` delegates the caller's **own** plain, non-directory filesystem
  descriptor — with that descriptor's own access, a writable one bounded by
  a mandatory extent ceiling — to the process *instance* `recipient` names — the
  attested `ProcId` the grantor read from an `Origin`, never a task id,
  which is redrawn once its task is gone. The instance is recorded with
  the delegation and `fd_redeem` admits it alone, so a pick that concludes
  after the requesting app exited cannot land on a later holder of its
  number. The grantor's uid + effective capability set are frozen beside
  the node the descriptor pins; the recipient-bound handle travels in-band
  and `fd_redeem` consumes it **once** (atomically — only after the
  descriptor allocation succeeds) into a descriptor of that node whose
  authority is the grantor's frozen identity and the grant's ceiling
  (`plans/OPENFILE.md`). Its reads (`fs_read` and the wired stream arm)
  are checked on the node under the **grantor's** frozen identity on every
  call; a read-only delegation
  refuses every write, and one handed on keeps the first grantor's
  authority and at most its ceiling (`plans/CAPABILITY_USE.md` CU6), so no
  chain forms and nothing widens. The grant is dispatcher-audited with
  `CAP_FS_ACCESS`, redemption is unprivileged and audited, and an
  exited recipient's pending delegations are reclaimed. `lib/rt`
  wrappers, `lib/abi-sys` `tairix_sys_*` stubs, and the regenerated C
  header carry the surface.
- **Protocol**: `WindowRequest::PickFile { window_id, purpose }` (op 4,
  status reply = acceptance only; the purpose is `Open` or
  `Save { suggested, formats }`, the formats what the requester can write and
  the one the document is in) and the conclusions
  `WindowEvent::FilePicked { window_id, handle, writable }` (kind 5,
  non-zero handle, `writable` a 0/1 byte) / `WindowEvent::PickCancelled`
  (kind 6), with the chosen name
  pulled once by `WindowRequest::TakePickedName` (op 6). The `lib/window`
  engine keys the pick to the attested owner, enforces one pending pick
  per window (`AlreadyExists`), at most `PICK_MAX_OPEN` per application and
  one folder pick per application until its files are taken
  (`LimitExceeded`), each refusal recording nothing and audited through
  `WindowHost::pick_refused`; it forwards acceptance through the
  `WindowHost::pick_requested` bridge, saying whether the application holds
  the front as an alert is judged (the activation spent when it does), and
  concludes only through `conclude_pick`, which requires-and-clears the
  pending pick and holds the name, so exactly one conclusion follows each
  acceptance; the client half is `WindowClient::pick_file` and
  `ask_picked_name`, whose answer lands as `Answer::PickedName`.
- **A folder pick** (`PickPurpose::Folder`) chooses a folder, never hands one
  over. The session lists it under its own authority and keeps its regular
  files — no links, each opened `NO_FOLLOW` — whose content type the
  requester's *signed* manifest associates, in the browser's name order, at
  most `WINDOW_FOLDER_PICK_MAX`. That bound is the kernel's
  `FD_GRANT_PENDING_MAX` less `PICK_MAX_OPEN`, by a compile-time assertion, so
  an application's one folder pick and the single grant of each other pick it
  may have open are pending at once within what one grantor may hold for one
  recipient. Each is delegated read-only, and `FolderPicked { files,
  left_out }` (kind 24) concludes; the app takes them one at a time with
  `TakePickedFile` (op 37), each reply a `PickedFile { handle, name }`. A
  minted delegation cannot be withdrawn, so the engine refuses a new pick on
  that window, and another folder pick of that application, while any is
  untaken, and a file whose grant failed is counted as left out rather than
  stated.
- **A subtree pick** (`PickPurpose::Subtree`) hands the folder itself over:
  opened to be listed without following a final link, granted under
  `GRANT_SUBTREE` — writable where the requester's signed manifest edits
  documents and the user may write the folder — and concluded with
  `SubtreePicked` (kind 35), redeemed as `tairix_rt::Dir::from_delegation`.
  The top level is never handed over, and the pick counts against
  `PICK_MAX_OPEN` as an open does.
- **The shared browser engine moved to `lib/browse`** (`tairix-browse`):
  the AW1 model/renderer/path-spelling hoisted out of the files app (its
  package is now the `Run` binary only) because the picker is its second
  consumer, plus the renderer-mirroring row hit-test
  (`render::entry_index_at`/`row_height`) the picker's clicks resolve
  through.
- **The chooser is a dialog.** It wears the window manager's frame
  (`DesktopShell::decorate_window`, fixed-size because the shared browser view
  renders at one geometry), so the user sees whose window it is, moves it by
  its title bar, and closes it. `window_control_event` therefore has two
  halves: the window-manager-local one (minimise, put-to-back, size toggle) is
  performed for *any* decorated window, and the app-ward event is produced only
  for a served one. Close on a session-owned window performs nothing there —
  what dismissal means is the owner's — and the serve loop routes the picker's
  to `SessionPicker::cancel`, which is the same conclusion Escape reaches. A
  host-side observer reconstructing a row's screen position adds the frame's
  own client inset (`WindowFrame::insets`) to the picker's outer top-left:
  `PICKER_ORIGIN` for the first picker of its own, `picker_origin(slot,
  scale)` for a later cascade slot, each kept on the work area.
- **The session's trusted picker** (`tairix_desktop_session::picker`):
  `SessionPicker` — a table of picks, as on macOS, each named by a `PickId`
  minted from a counter and never reused, so every message about a pick
  names it and an answer for one that has closed reaches no later one (a file
  made for it is taken back). One pick to a window, at most `PICKS_MAX`
  together (`Busy`, audited as `PICK_REFUSED`); each lists afresh under the
  session's own authority (a refused listing refuses the pick) through a
  listing slot and a watch of its own. An open or a folder pick is a
  session-owned window of its own in the lowest free cascade slot from
  `PICKER_ORIGIN` (`picker_origin`), kept on the work area, and a save a
  dialog over the requester's window. Each is titled by the requester's
  attested name, takes the keyboard as it opens only when its application
  holds the front (otherwise it opens beneath the window the user is in), and
  ignores clicks for `ALERT_ARM_NS` after it is first on screen. Key
  (`Down`/`Up`/`Enter`/`Backspace`/`Escape`) and click (shared hit-test)
  navigation, conclusions delivered by the `Run` binary's per-volume readers
  and privileged tail (the open — read-write for an owner whose attested
  bundle edits documents, where the user may write — → `fd_grant` to the
  owner's attested instance, which is what the compositor records as a
  window's owner → `fs_close` → `FilePicked`, any refusal honestly
  `PickCancelled`), and a requesting window's death takes its pick down via
  the `ShellWindowHost` bridge. The session's manifest gained
  `CAP_FS_ACCESS` (AppInfo + kernel pin) — the CU6 trusted-UI widening.
- **The consumer**: `userland/apps/view` (`view.app`, a program-library
  entry), manifest `CAP_CONSOLE_WRITE` + `CAP_SHM` + `CAP_PROC_SPAWN` and
  deliberately **no filesystem capability** — it window-creates, asks
  `pick_file` when it was handed no document, redeems the delegated handle,
  reads the document under a fixed input-byte ceiling, and streams it to its
  own capability-empty decoder (`plans/VIEW.md`); cancellation shows a notice.
  The read-only *text* viewer that first proved this path is deleted: its
  design was a text pager, and the property AW5 turns on — an application
  holding no filesystem authority reading exactly the one file the user chose
  — is what `view.app` now carries.
- Coverage: kernel grant/redeem/delegated-read/withdraw unit tests, the
  window-protocol round-trip/fail-closed tests (decoders remain in
  `fuzz_decode`), the `lib/window` loopback pick suite, the `lib/browse`
  hit-test tests, the session picker suite, and the viewer engine tests.
- **Guest coverage: a vertical per route, and one for pickers up at once.**
  Each is a dedicated sibling rather than a stage bolted onto the autoload
  script, whose every delivery count, reply index, and cascade slot would
  shift under it (and which is the D15 freeze case, so a security path's only
  guest coverage must not live on it). `filepick_qemu_aarch64` drives the
  **picker** route — library → `view`'s row → its bar slot → the planted
  document's row, gated on the session's own `PICKER_SHOWN`, passing on
  `desktop fd_grant` then `view fd_redeem`. `filepicks_qemu_aarch64` holds two
  pickers of the viewer's two windows up at once, the later cascaded above,
  and concludes each on its own, passing on two `desktop fd_grant` → `view
  fd_redeem` chains from the one attested viewer task. `handover_qemu_aarch64` drives the **three-principal** route the
  file manager uses (`plans/VIEW.md`): activating a planted picture in a
  file-manager window through the item's own context-menu *Open* row, passing
  on two complete relays of `files fd_grant` → `desktop fd_redeem` →
  `desktop fd_grant` → `view fd_redeem`, the viewer's two redeems required to
  come from the same kernel-attested task, and each latched step printing its
  own marker so a failing run names the missing hop. A host-side observer
  reconstructs a gesture into a *cascade-placed* window through
  `reconstruct_manager_item_click`, the counterpart of
  `reconstruct_pick_click`, which aims into the picker of a given cascade slot
  by the arithmetic above.

### AW6 — app-owned popup surfaces `[x]`

Done. What now holds:

- **Protocol**: `WindowRequest::CreatePopup { parent_window_id,
  shm_handle, event_endpoint, frame_count, width_px, height_px,
  stride_bytes, format, offset_x, offset_y }` (op 11) — an undecorated,
  parent-anchored surface any app opens for an overlay its own window
  would otherwise clip. Its own variant, not extra `Create` fields,
  because a popup carries no title (never a taskbar entry) and no
  `resizable` flag. The frame-layout block is shared verbatim with
  `Create`/`Resize`, so one definition validates the geometry of all
  three. The popup is named and answered as a `Create` is.
- **Placement is parent-relative; the session resolves and clamps it.**
  An app is never told its own window's screen position — a bundle hosting a
  foreign desktop alone places its windows itself — so the offsets are
  physical pixels from the **parent's client origin** and any signed
  value is legitimate. `ShellWindowHost::popup_opened` adds them to the
  parent's live client origin and clamps the whole popup on screen with
  the shared `tairix_geometry::Rect::clamped_onto`, which the one plate
  placement rule (`tairix_controls::plate_rect`) also ends with, so there is one
  placement clamp.
- **Engine rules** (`lib/window`): no kernel caller; the parent must be a
  live window the attested caller owns (foreign *and* unknown parents both
  answer `NotFound`); the geometry is validated exactly as `Create`; the
  popup's frames are charged against the same per-client byte budget; the host
  is told before anything is committed, so a refusal leaves no record, no
  id consumed, and the mapping dropped. One shared `TransientSpec` describes
  the request on both halves (`WindowClient::create_popup`).
- **Undecorated by construction**: the session opens it through
  `DesktopShell::open_popup_window` (compositor `add_transient_window` +
  focus), which never decorates and never opens a taskbar entry — the path
  the trusted picker already used. No protocol "undecorated" bit exists.
- **Stacking is the compositor's, held by the restack itself**: a popup is
  its parent's *transient* (`Compositor::add_transient_window`), stacked
  directly above its owner, and `raise`/`lower` move the family as a unit
  whichever member is named — so nothing can land between them and nothing
  re-asserts the arrangement per frame. The per-wake re-assert this plan
  originally specified was a defect: it dropped the parent's retained
  frosted backdrop every frame, costing a translucent blurred terminal a
  full-window blur per pointer sample its open menu saw
  (`plans/FIX-DESKTOP-SPEEDUP.md` D.10). The session still records the link
  on its `WindowRecord`, but only to choose a close's teardown.
- **Lifetime**: closing the parent (channel close, frame control, or
  `client_exited`) tears down every popup keyed to it; closing a popup's
  own id tears down only the popup. The session clears the link on both
  paths.
- **Consumer**: the terminal's settings sheet is a popup, sized from the
  sheet's own preferred extent rather than the window's, with popup-local
  event coordinates demultiplexed on
  `WindowEvent::window_id` (`plans/GUI-TERMINAL.md` §9) — which, since the
  terminal became one process with many windows, is also how a delivery is
  attributed to the *window* it belongs to.
- Coverage: `lib/abi` round-trip + fail-closed decode tests (reserved
  tail, zero ids, reserved endpoint, signed/negative offsets),
  `lib/window` loopback popup suite (round trip, present/close on the
  popup id, foreign/unknown parent, the shared cap, kernel refusal, a
  refused host committing nothing, parent-close cascade, dead-client
  teardown), the session suite (undecorated + off-taskbar placement at the
  parent's client origin, screen clamp, unknown parent, popup close
  leaving the parent's task, the pair staying glued through an intruder
  raise, and a popup hover repainting only the popup), the compositor's own
  transient suite, and `lib/geometry`'s `clamped_onto` tests.

### AW7 — tool windows `[x]`

For Paint's floating panes (`plans/PAINT.md` PT28). A tool window is the
decorated counterpart of a popup: a transient of one of the caller's own
top-level windows that the user moves by a mini title bar the window manager
draws (`plans/COMPOSITOR-WORK.md` stage M).

- **Protocol**: `WindowRequest::CreateTool { parent_window_id, shm_handle,
  event_endpoint, frame_count, width_px, height_px, stride_bytes, format,
  offset_x, offset_y, carry, title, sizing }` — the popup's geometry block and
  parent-relative offset (of the client), a `WindowTitle`, `carry`, the place
  along the band, from the client's left edge and within its width, to hold
  under the pointer, and `sizing`, the `WindowSizing` block a `Create`
  carries, decoded and refused on the same terms. Both halves describe one
  through `ToolSpec`, a `TransientSpec` plus the carry, title and sizing; the
  engine opens both kinds through one transient path
  (`WindowServer::open_transient`).
- **Resizable where it asks**: a tool window with a range has resize edges and
  Close alone, never a maximize, and is held to its range as a window is; each
  size a drag settles is a `WindowEvent::Resized` on the tool window's own id.
  `SetSizing` restates its range, and one changing its kind is refused
  (`NotSupported`), as a window's is. The document host re-maps the tool window
  at the size given, hands it to `DocumentView::tool_resized`, restates the
  range its view asks for, and repaints that tool window alone.
- **Carried open**: when `carry` is set and the parent holds the seat's
  primary press, the session ends the parent's client grab without a release,
  places the tool window with that place of its band, halfway down, under the
  pointer, and starts the window manager's move of it (`InputRouter::carry`).
  Otherwise the offset places it, clamped on screen; `carry` never moves a
  window the user is not holding.
- **Moves are reported to the owner, relative to the owner**:
  `WindowEvent::ToolMoved { window_id, over, ended }` per move sample and at
  its end, `ToolOver::Parent { x, y }` over the parent's client area with
  nothing but the tool window itself above it there, else
  `ToolOver::Elsewhere`. The hold-back folds samples and never sheds an end.
- **Lifetime and stacking**: a floating transient (`add_floating_window`) —
  above its owner, moved in the family by `raise`/`lower`, raised above its
  floating siblings when pressed, off the taskbar and the window picker,
  closed with its owner. A family hides and shows with its owner, popups and
  tool windows alike. It takes the keyboard when pressed, never because its
  family was raised (`family_front` passes it over). One level only: a
  transient's parent is a top-level window of the caller's, never a transient
  or a layer surface (`NotSupported`), for popups as for tool windows. Not
  opened while the seat is held, since opening restacks the family.
  `plans/RISCOS-EMULATOR.md` RO33 plans what a hosted desktop's windows need:
  - top-level windows its programs place on the work area, the one case in
    which an application knows where its windows are;
  - attached windows, at any depth, that follow their parent;
  - borderless top-level windows;
  - client-initiated move and resize;
  - relative moves, with move deltas reported;
  - restacking among one's own windows.
- Coverage: `lib/abi` round trip and fail-closed decode (zero parent, a
  reserved endpoint, a bad extent, a dirty or out-of-band carry, an over-long,
  dirty or control-character title, a dirty, crossed or fixed-with-a-range
  sizing) and the fuzz decode table; the `lib/window` loopback suite (its own
  host path, close alone, a transient's transient refused, the shared budget,
  parent-close cascade, a resizable one told its size on its own id, a kind
  change refused) and the host's refit rules (`docapp/refit.rs`); the
  compositor's floating-transient, family-visibility and carry tests; the
  resizable tool frame's edges and no maximize; the session suite (framed, off
  the taskbar, keyboard left alone, retitle, minimise hiding the family, carry
  under a held press, `ToolMoved` over and off the parent, refused while the
  seat is held, resized within its range and never maximized, its range
  restated but never its kind) and the hold-back's fold and end rules.

### AW8 — alerts `[x]`

An alert is a refusal, a warning, a notice or a question, stated in a window of
its own that the desktop draws. It is never drawn inside, clipped to or placed
against the window that raised it, so a message is never cut to fit, and no
application draws the chrome that names who is speaking.

- **Protocol**: `WindowRequest::OpenAlert { event_endpoint, owner_window_id,
  alert }` carries an `AlertSpec`: a severity (`Error`, `Warning`,
  `Information`, `Question`), a headline, an optional detail, and one to
  `ALERT_MAX_BUTTONS` buttons, each a label and a role (`Plain`, `Default`,
  `Cancel`, `Destructive`). The reply mints the alert's id. The answer,
  `WindowEvent::AlertClosed { alert_id, outcome }`, arrives exactly once:
  `Chosen { index }`, or `Dismissed` when the alert was withdrawn
  (`CloseAlert`), its owner closed, or the session took it down. The request
  needs no capability: its scope is the caller's attested identity, a named
  owner must be one of the caller's own top-level windows, and an application
  with no window may raise one. An alert is not a security decision and is not
  logged.
- **Bounds**: headline, detail and label bytes, the button count, and the
  alerts one application may have up (`ALERT_MAX_OPEN`) are containment bounds.
  Text is UTF-8 with no control character but the detail's line feed; at most
  one button is `Default` and one `Cancel`, and at least one destroys nothing,
  so every alert can be declined. A spec that breaks a rule is refused whole,
  and a refused request mints no id. The request names the caller's own event
  mailbox or is refused.
- **The window**: laid out as §0 requires, sized to what it says: as wide as
  its text needs up to a readable measure (`MEASURE_EMS` ems of the body
  face), never narrower than `ALERT_MIN_WIDTH` or its button row, and exactly
  as tall as its content, each within the screen's share. Past that share the
  whole text, headline included, scrolls a line at a time and the buttons stay
  at the foot; nothing is elided. A density change lays the window out again.
  RISC OS's
  error box is the model: the severity mark on the left, the text beside it,
  the buttons along the foot at the right, wrapping to a row above when they
  do not fit across. The frame is `WindowFrame::dialog()`,
  a title band seating only put-to-back and no resize edge, and the session
  titles it — "Error from *App*", "Warning from *App*", "Message from *App*" —
  with *App* the bundle's attested name — or, for a bundle titled as the
  desktop, its bundle path.
- **Placement and stacking**: centred across the screen a third of the way
  down, each further alert one cascade step on. An alert with an owner is its
  transient: it rises with the owner and holds it modal, so no press, motion,
  key, scroll or drop reaches the owner's client until it is answered, while
  the owner's furniture still works; only a release does, so a press begun
  before the alert is not left down. An alert with no owner is a top-level
  session window, off the task list.
- **Focus is earned**: an alert takes the keyboard only when its owner's family
  or its application holds it, or when it answers the user's own gesture;
  otherwise it opens beneath the window holding the keyboard and waits. Its
  buttons arm `ALERT_ARM_NS` after it is first shown, so input meant for what
  was there cannot answer it. One that held the keyboard hands it, as it comes
  down, to the alert behind it holding the same window, else that window, else
  the window it took it from — or leaves it on the desktop when that is gone.
- **Keys**: the focus starts on the default button, else the cancel, else the
  first that destroys nothing, so a stray `Enter` never destroys. `Enter` and
  `Space` press the focused button, `Escape` the cancel one or the only one,
  and `Tab`, `Shift+Tab` and the arrows move along the row.
- **One renderer**: `lib/controls`' `Alert` lays out and paints the client area
  and reports `AlertAction` and the damage it caused; the session's `alert`
  module owns the windows, placement, modality and answers, and paints the
  damage input left once after the drained run, into the window's kept frame. The desktop's own refusals and questions are
  notices of the same service, answered to no client.
- **Who raises them**: every error and question put to the user — the file
  manager's refusals and delete questions, the document host's open and save
  failures and its save-changes question, a document the viewer or the player
  cannot open, a window an application was refused (`app::refuse`, every one
  built by the one `notice_alert`), the picker's replace question, the
  session's confirmation and resolution prompts, and a refused drop
  (`plans/NEW-TASKBAR.md` T21). Forms and progress are not alerts, but
  neither is drawn inside the window it serves: each is an owned dialog
  window (§0).
- Coverage: the `lib/abi` round trip and fail-closed decode; the `lib/window`
  loopback suite (answered exactly once, an owner that is the caller's own
  top-level window, an ownerless alert, the per-application bound, a refusal
  that spends no id, withdrawal); `lib/controls`' `Alert` (the content-sized extent, the
  measure and the minimum, a headline wrapped whole, scrolling past the
  screen's share with the buttons kept, a density change, the button row,
  focus and keys); and
  the session suite (title, placement, owner modality, arming, earned focus,
  withdrawal, a density change, desktop notices).

## 2. Documentation

`docs/src/desktop/apps.md` carries the app-side design as each stage
lands; the window protocol joins `docs/src/desktop/wm.md` (AW2/AW3); the
ABI additions keep `docs/src/architecture/syscalls.md` and the generated C
headers current in the same change (§9, §13).
