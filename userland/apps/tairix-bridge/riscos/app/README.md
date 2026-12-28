# tairix-riscos-app

`TAIRiXBridge.app`, TAIRiX Bridge on the desktop (`plans/RISCOS-EMULATOR.md`
§15.3): the front end, and — re-entered as a capability-empty worker — a
session itself. The description is `docs/src/desktop/tairix-bridge.md`.

Its notices are [the bridge's](../../README.md).

Stability: `experimental`.

The library is host-tested:

- `memory` — a session's memory divided: its worker's ceiling, the guest's
  RAM within it, the decoded pages and the slot each launch is given.
- `opening` — what an open hands over, gathered into launches taken whole,
  a document's claimant taken out of what its launch boots, and when the
  desktop is told everything was taken.
- `launch` — the lines a launch runs, and the boot resources and platform an
  isolated session starts with.
- `launches` — a session's launches followed: the boot's and each `!Boot`'s
  gate, each `!Boot` once per session, the copies kept to run again and whether
  one is moved to machine mode unasked, a program that ends having shown the
  user nothing, and an isolated session's end.
- `offer` — the offer to run a program again in machine mode, followed by
  its alert.
- `moved` — what the user is told of a program moved there unasked.
- `kept` — the launches waiting for a session's HostFS worker.
- `begin` — the real time and the zone a session starts with.
- `provenance` — which session a launch runs in, and what came of asking for
  the documents folder, given to one shared session at a time.
- `screen` — a context's screen as its window shows it, the cursor and the
  pointer drawn over the guest's lines.
- `input` — the keys, the buttons and the pointer a screen gives its guest, and
  the keys held at the desktop's windows.
- `bar` — a screen window's bar and its menu.
- `debugger` — a session's debugger window.
- `tasks` — a session's status window, the Task Manager's view of it, and how a
  list of machines names it.
- `picks` — the files picked from the status windows, followed until each runs.
- `pacing` — how a session's sound is paced, and when its speaker's notices
  are watched.
- `settings` — the application's settings and the form editing them.
- `slot` — the application's icon-bar slot: Info, the machines running, each
  opening its status window, and Quit, which alone ends the application.
- `worker` — the worker's half of a session: the kernel made with every
  module, its caches keyed as the front end began it.
- `events` — the diagnostic records.

`src/run.rs` is the bundle's `Run`: the front end's windows, sessions and
workers (`src/run/`), and the session-worker role. A session runs with no
window until it has a problem to tell or the user asks for it. It holds no
`unsafe` code.

It requests `CAP_SANDBOX_SPAWN` and `CAP_SHM` to start each session's worker
with its screens' ring, `CAP_CONSOLE_WRITE` for its diagnostics on standard
error, and `CAP_LOG_EMIT` for its records.
