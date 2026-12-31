# Login: the session authority (`userland/session/login`)

`tairix-login` is the machine's **session authority**: the only component
that reads the user database, verifies a credential, and starts a session
under another account. It runs one round after another for the lifetime of
the machine, and each round collects a credential either at its own text
prompt or through the [graphical login screen](greeter.md), which is a
separate, unprivileged process that draws and types but decides nothing.
The installed binary lives at `/System/Services/login.app/Run`.

Which session runs is **system policy, never a per-login prompt**: the
graphical desktop by default, when the effective session type is graphical
**and** a graphical session is available this round, otherwise the
authenticated account's text shell. A graphical choice the round cannot
honour degrades to text — never crashed, never errored. The desktop is a
component the graphical login starts; no typed word runs it.

The **effective session type** comes from `effective_session_kind`, the
one definition of the precedence (`plans/NEW-DESKTOP-LOGIN.md` G1):

| Input | Effect |
| --- | --- |
| the operator's Supervisor choice (`continue text` / `continue gui`), read from the kernel through the ungated `boot_session_get` syscall | wins for this boot only; never persisted |
| the administrator's stored `os.loginType` (`text` \| `graphical`) | decides when the operator made no choice |
| neither, on a machine that carries no configuration | `graphical` |
| neither, and the store could not be reached | `text` for this round |

The last two rows are a distinction, not a detail. A round that runs
before the root unlock mounts `/System/Settings` can read nothing, and
treating that as "no configuration" would boot the compiled default over
an administrator who had configured the opposite. So an unreachable store
decides nothing: the round runs the text prompt, which is always
available and contradicts no stored choice, and the next round re-reads
once the volume is up. A *reachable* store holding no document is a
genuine "no configuration" and does take the default. An unreachable
store withholds only a default — the operator's `continue gui` still
wins on the very first round.

The two are told apart by the refusal one read of the document returns,
classified once in `ConfigStore::from_read`. A mount whose backing volume
is not registered fails closed with `NotImplemented` and never falls back
to another volume, so that refusal — and only that one — means "ask again
later". Every other refusal came from a live volume: an absent document,
a denied read, a fault. Absence is deliberately **not** inferred from the
document's *directory*: one read of the document as it stands — the
administrator's layer, else the image's (`docs/src/lib/sysconfig.md`) — is the
whole answer, so nothing about the directory can pin a fresh installation to
the text prompt however capable of a graphical login it is.

The same read gives the login screen the machine's zone: login hands it the
configuration's `time.zone` as `TZ`, so a screen that reads no file still tells
the time in the machine's zone.

The crate is `no_std` (with `alloc`), has no `unsafe`, and depends only on
the audited `lib/*` crates `tairix-abi`, `tairix-caps`, `tairix-log`,
`tairix-users`, and `tairix-vt` (the shared terminal-control vocabulary the
read line discipline keys off), so a userland service never links a kernel
or driver crate — and, in particular, never a graphics crate: the drawing
stack lives in the greeter, not in the process that can mint any user's
identity.

## The policy machine, not a credential store

`login` decides *what* to prompt for, *when* to retry, and *which* session
to start. It deliberately does **not** read the credential store, hash a
password, or speak to a terminal device. Verifying the offered password
against the stored hash (with `lib/crypto`'s constant-time primitives) is
the `Authenticator` seam's job; `login` never sees the stored hash.

## Which login a round runs

Before each round `supervise` reloads the user database, and the round
puts the graphical login screen up when **all** of these hold — otherwise
it runs the text prompt:

- the effective session type is graphical (the table above);
- the greeter bundle is installed;
- the desktop bundle is installed;
- a display service answers the reserved `DISPLAY_ENDPOINT`;
- the reserved `session-v1` endpoint was bound at startup.

The middle three are re-probed **every round**, so a display service that
came up after boot arms a configured graphical default at the next round
and one that vanished degrades it again. Every absence selects the text
prompt; none of them is an error. A login that could not bind `session-v1`
has nothing for a login screen to ask, so it audits
`SESSION_ENDPOINT_UNAVAILABLE` once at startup and every round runs the
text prompt rather than claiming a rendezvous nothing answers.

Each round records what it chose as `ROUND_CHOSEN`: the login it runs, the
effective default, and what kept a graphical one from it (no desktop or
login-screen bundle, or no display service, with the call's refusal).

A text prompt does not wait for its round to end to notice a graphical
login becoming possible. It parks on one wait-set holding its console's
input and the `DisplayOutput` and `Mounts` notices — the display service
announces itself once its rendezvous is bound, and the bundles and the
settings store live on mounted volumes. On a notice it re-probes, and if
the round would now be graphical while nothing is typed at the username
prompt, the round ends (`TEXT_ROUND_SUPERSEDED`) and the next one puts the
login screen up. A notice that lands while someone is typing is weighed at
the next untouched prompt instead. That is what lets a machine whose display
service binds after login's first round — a display engine waiting on its
clocks and encoders — reach the graphical login without anyone logging in
first. A prompt a failed graphical round fell back to never gives way, so a
broken login screen is not retried at every move of the display. A console
the wait-set cannot watch is recorded once (`TEXT_ROUND_UNWATCHED`), and its
prompt reads exactly as before.

The first round of a boot whose default is the graphical login gives a display service
that is not there yet half a second to come before it prompts, and prompts at once if
somebody types. The boot lets go of the screen and of login in the same moment, and an
engine that waited for the screen has it a few hundredths of a second later: the
prompt would be on it for a blink.

The bundle probes are a read-only `fs_open` of each `Run` path, closed
again at once: the probe wants existence, not bytes, and keeps no
descriptor. The display probe is one `Query` call — login holds no seat
lease, so a live service answers it with a typed refusal, but *any*
well-formed reply proves something is serving the reserved rendezvous,
while an unbound endpoint fails the call itself. The probe learns nothing
about the seat and gains no authority.

## Who has the screen

Holding `CAP_DISPLAY` is not enough to take the screen: the kernel admits only the
party the seat is given to ([Who may take the
screen](../desktop/seat.md#who-may-take-the-screen-stage-d14)), and login is the
service that gives it, holding `CAP_SEAT_ADMIN` for that.

- A **login screen** or a **desktop** is given it alone, as it is started, and
  takes it when called. Both are started with a pipe for their standard input and
  wait there for the one byte that is the call. A desktop first makes itself ready:
  whoever the seat is given to may ask what its display runs, so it is laid out for
  that screen before it has it. One let go uncalled leaves, and the seat is
  nobody's again, as it is where a session to be brought back could not be woken.
  Nothing a desktop starts may take the screen, then or later.
- A **text login** is given it whole, with the spawn that starts its shell, so a
  program run from the shell — or elevated from it, which joins the same session —
  may draw on the screen.
- A desktop that **steps aside** has it taken away at once, and gets it back only
  with its next call. So a session left in the background, and everything in it, can
  put nothing before the next person at the machine.

Nobody is called to a screen the last holder has not left. A desktop that stepped
aside plays its fade first, so login waits on the seat's lease (the `DisplayLease`
notice) until it lets go; the login screen loads meanwhile. One still there after
`SESSION_LEAVE_GRACE` (3 s) has the seat revoked from it (`SEAT_TAKEN_BACK`), so a
session that will not leave keeps nobody else from logging in. The text prompt
waits the same way, the seat left to nobody first: it is on the text console, which
has the screen only once the desktop has left it, and nobody else is on their way to
it. So has the reason a desktop could not be started, until the next login screen is
up.

## The graphical round

1. **Start one login screen** — `/System/Services/greeter.app/Run`, spawned
   as the `greeter` service account (uid 16) on login's own console — and call it
   to the screen once nobody else holds that.
2. **Serve `session-v1`** while it runs, on the same wait-set that
   supervises it. Anything already queued on the endpoint is answered and
   discarded before the screen starts, so a round never inherits a call
   posted while it was not listening — the endpoint holds one call, so an
   uncollected request from an unauthorised poster would otherwise block
   the next legitimate one.
3. **Start the accepted account's desktop at once**, while the screen fades, and
   give it the seat. A desktop has a second's work before its first frame — its own
   program to load, the stores to read, itself to lay out — and needs to hold no
   screen for any of it. It is started with `SESSION_WHEN_CALLED` and a pipe for
   its standard input, does that work, and waits on the pipe. An account with a
   live session to resume is given none.
4. **The screen exits `0`** once it is black, which also frees
   the seat. The authority learns *which* account was accepted from its own
   authenticator, never from anything the login screen said.
5. **Bring that account's session to the foreground**: one byte down the pipe
   calls the waiting desktop to the screen, or a session to resume is given the
   seat and woken, and the authority supervises it until it ends or steps aside;
   then it opens a fresh round.

What a graphical login starts — the login screen, the desktop, and the monitor and
file manager a desktop comes up with (`GRAPHICAL_LOGIN_PROGRAMS`) — is in memory by
then. As `login` starts it asks for each in turn on a thread of its own
(`tairix_rt::spawn_prepare`), and the kernel reads and verifies them while the machine
waits for its root to be mounted, and then for somebody to log in: not before it has a
keyboard, which the whole boot waits for, and using the disk only
while nothing else does. One that is not installed, or that there is no room to keep,
is read as it is started; one started before it is ready waits for what is already
being read. With the login screen in memory it has the font service up as well
(`tairix_rt::services`), which draws the letters the login screen's first words are
made of ([The store](fontd.md#the-store-discovered-not-hardcoded)), and lets it go
at once: the service lingers long enough for the login screen to come, and ends on a
machine that logs in as text.

The pipe closed with no byte lets the desktop go, and it leaves having shown
nothing: the login screen named another account since, or the authority died. So
one desktop at most waits, and only the account named last is ever shown. A
desktop that could not be started early — no pipe, a refused start — is started
once the screen is free, and its refusal is stated there.

A login screen that exits without an accepted verdict — it failed to start,
was dismissed, or died — is audited (`GREETER_FAILED`) and restarted. After
three consecutive failures the round says so on `stderr`, audits
`GREETER_DEGRADED`, and runs the text prompt instead: a broken login screen
can never leave a machine impossible to log in to.

## `session-v1`, the login screen's channel

At startup login binds the reserved `SESSION_ENDPOINT` for the process's
lifetime. A reserved id needs `CAP_IPC_BIND_PRIVILEGED`, so a squatter
cannot impersonate the authority; senders are unrestricted and the capacity
is one, because each exchange is serialised by design and who may *post* is
not the security boundary — placement and identity are enforced per
request.

| Request | Sent by | Reply |
| --- | --- | --- |
| `Accounts { offset }` | the login screen | one `AccountPage`: a shown name (`UserRecord::shown_name` — the human-readable one, else the login name), a login name, and a live-session flag per account, plus the whole list's `total` |
| `Authenticate { username, password }` | the login screen | a verdict. It starts nothing |
| `ZoneStore` | the login screen | a zone-store reply: the handle of a read-only delegation of `/System/Zoneinfo/zones.tzx` minted to the caller, or none |
| `Background` | the presenting desktop session | a verdict: the session is now recorded as background |

The list is **paged** because a machine may have more accounts than one
reply could hold; a client walks pages until it has `total` of them. A
record carries only what a tile draws — never a password hash, a uid, a
capability ceiling, or a home path — and only accounts a login could
actually succeed for are offered (active, with both a home and a shell), so
the chooser never invites someone to type a secret at a tile that could
never accept it. "Which accounts exist" and "which are already logged in"
are one question about one set of records, so they are one request with a
flag per record rather than two answers that could disagree.

`Authenticate` itself starts nothing: it answers a verdict, and the
authority acts on its own loop, so a compromised login screen can never
choose which program runs as the authenticated user.

`ZoneStore` exists because the login screen holds no `CAP_FS_ACCESS` yet
tells the time in the machine's zone. The authority opens the store, mints the
caller a read-only delegation and closes its descriptor at once; it never reads
the store, so no store parser joins the process that adjudicates passwords.
Refused and absent are the same answer: none, which the screen reads as UTC;
a store that could not be delegated is recorded with its error
(`ZONE_STORE_WITHHELD`).

### The gate

Every request is checked against the caller's **kernel-attested** identity
(`call_peer_origin`), never a claim in the message. In order, each step
failing closed:

1. **Shape** — the frame must decode. Decoding is bounded, total, and
   touches no state, so it may precede the identity checks; all it decides
   is which *shape* of refusal an unauthorised caller gets back.
2. **Placement** — the attested console must be login's own, exactly as for
   the elevation broker.
3. **Identity** — `Accounts`, `Authenticate` and `ZoneStore` require the
   attested uid to be the `greeter` service account. `Background` requires the attested uid
   to own the entry the session table records as the foreground one: the
   greeter holds no session and is refused it, a background session cannot
   use it to take the screen back, and nothing else can take the screen
   away from the person using it.
4. **Adjudication** — only now is any state read or changed.

### One refusal, and an empty page

`Refused` has no reason field at all. An unknown account, a wrong password,
a locked account, an authority with no database, and a caller that is not
the greeter are indistinguishable on the wire, so a reply can never be used
to probe for accounts; why a login was refused lives in the audit trail
alone. The verify path is timing-equalised in `lib/users`, as the text
prompt and the elevation broker already are.

The one thing a refusal carries is `retry_after`, the remaining per-account
cooldown — a screen that could not say "wait thirty seconds" would leave
the user pressing a key that silently does nothing.

An unauthorised or undecodable request is answered with a well-formed
**empty account page**, never an errno, so a client bug reaches the login
screen as the protocol fault it is rather than being shown to the user as a
wrong password. A refusal is always shaped like the request that was sent,
so a stranger cannot tell a placement refusal from any other.

The request buffer holds an offered secret, so it is zeroed on every path
out of the handler. The secret is never logged, never placed in an
`stdinfo` record, and never carried in a reply.

## The attempt budget

Guessing at a password costs nothing but keystrokes, so the authority
meters it. The budget lives here rather than in a surface deliberately: a
client-side limit would be duplicated in every surface and trivially
bypassed by a caller that simply does not implement it.

There is **one** budget, kept for the life of the process, and every
surface that checks a password charges it: the login screen, the text
prompt, and every elevation form, the screen lock's own-password check
included. Guesses at one account therefore cannot be spread across
surfaces to buy more of them. The text prompt checks it as soon as a name
is typed, so a cooling account is told how long to wait before its password
is even asked for, and another account can log in meanwhile.

- **Three free attempts** per account, matching the text prompt's per-round
  budget — mistyping a password is ordinary human behaviour and must not
  put a delay in front of the person at the machine.
- **The fourth refusal costs five seconds**, and every further one doubles
  it to a **five-minute** cap. Capped rather than unbounded, so an account
  cannot be delayed out of use: a retry is always within a knowable time.
- **Per login name**, so a wrong password for one account never delays
  another.
- **Monotonic**: every instant is the caller's reading of the monotonic
  clock, so a cooldown cannot be shortened by moving the wall clock. The
  engine reads no clock of its own.
- A cooling-down account is refused **before** the authenticator is called
  — the point of a cooldown is that the guess is not adjudicated at all —
  and an attempt made during one does not extend it. A success clears that
  account's entry.

The table tracks **sixteen** accounts. That is a validation bound over
names an untrusted caller chooses, not a capacity that grows on demand: a
table that grew would let a caller cycling invented names allocate without
limit. A newcomer takes a free slot, or the entry whose cooldown expired
longest ago — a heavily-guessed account has the longest cooldown and so the
latest deadline, which makes it the *last* entry such a caller can
displace. When every entry is still cooling down, the newcomer inherits the
table's **shortest** remaining wait instead of evicting anyone: cycling
invented names buys no unmetered guess, and the wait is by construction
bounded by the time until the soonest slot frees.

## Live sessions and fast user switching

The authority keeps the **session table**: one entry per account with a
live desktop session, holding its uid, its task id, and whether it is the
foreground one. At most one entry is foreground, enforced by construction —
promoting one demotes whatever held it. The wake mailbox is *derived* from
the task id (`session_wake_endpoint`) rather than stored, so the id the
authority posts to and the id the session bound cannot drift apart. The
table is also what supplies the login screen's live badge.

**Switching away.** The presenting desktop session sends `Background`. Only
on `Accepted` does it fade, tear down presentation and release the seat —
releasing first would black the screen with nobody drawing. It keeps
running and parks on its wake mailbox; the authority keeps its entry, gives the
seat to nobody, and puts the login screen back up once the screen is free.
Before each round the authority reaps any
background session that has exited meanwhile and forgets its entry
(`SESSION_ENDED`), so a session that dies while switched away neither
lingers as a zombie nor reads as live.

**Switching back.** When the login screen accepts an account that already
has a live session, the authority does **not** start a second one: it gives that
session the seat, wakes it through its mailbox and promotes it
(`SESSION_RESUMED`). A
wake that cannot be delivered means the session may already be gone, so it
is reaped non-blockingly to find out — a reaped session leaves the table
and a fresh desktop starts, while one still running keeps its entry and the
round returns to the login screen rather than duplicating a desktop for one
account. Returning to a background session still requires a successful
`Authenticate` for it; there is no path from the login screen to a live
session without one.

**Logging out** is different, and the round tells the two apart explicitly.
A session that *exited* loses its entry and is audited as ended; one that
*stepped aside* keeps its processes and its entry and stays resumable — the
broker already audited that decision, so nothing is recorded twice.

**When the authority itself exits** (a dead console; PID 1 relaunches it)
it drains the table newest-first, sending every entry `SessionWake::End`, so
each desktop can close its windows first. An undeliverable wake is audited and
skipped, never retried. The authority then waits for the sessions it told, on
their exits, for at most `SESSION_END_GRACE` (10 s), and exits: every session
it started is nested in the one anchored at it, so the kernel ends whatever is
still running (`docs/src/architecture/sessions.md`) and nothing is left
unreachable behind a relaunched authority.

## The text round

`Login::run` repeats a bounded loop that **fails closed**:

1. **Prompt** for a username (echoed in the login box) and a password
   (never rendered, via the `LoginView::read_password` seam).
2. **Authenticate** the `Credentials` through the `Authenticator`, unless
   the account is still cooling down (`GuessMeter`), in which case the
   prompt says how long is left and asks for no password (`AUTH_COOLING`).
   Every decided attempt is charged to the shared budget; a rejected one is
   audited and consumes one try, and the bounded round means a stuck or
   hostile console can never spin forever.
3. On success, **decide the session** — pure policy, no prompt — and hand
   the authenticated identity to the `SessionLauncher`: the desktop when
   the effective session type is graphical and a graphical session is
   available this round, the account's own shell otherwise.

If the attempt budget is exhausted, login launches nothing and returns
`LoginError::TooManyAttempts`. A terminal that cannot be read aborts with
`LoginError::Console`, and an authenticated user whose session will not
start returns `LoginError::SessionLaunch` — every terminal outcome is
fail-closed.

The text round keeps no session-table entry, so a session it starts cannot
step aside; fast user switching is a property of the graphical round.

## The sounds of a session

The authority owns a session's start and end, so it is the one principal the
cue authority lets make their sounds ([`soundd`](./soundd.md)). It cues
`Login` once a session is started — text, or a fresh desktop, never one a
switch resumes — and `Logout` once a session has ended, never when a desktop
only stepped aside and never for one the loader refused: that session never
ran, so nobody logged out. A desktop the loader refused is recorded as
`SESSION_LAUNCH_FAILED` with the loader's `reason`, and the reason is written
to login's own stderr, rather than as an ordinary `SESSION_ENDED`. Each cue is
posted and its answer collected from the supervision wait-set, so a sound
never delays a prompt or a session.

## The terminal a session leaves behind

A text console is shared by everyone who sits at it, so the end of a
session is a boundary, not just a return to the prompt. Whatever the
session left on the terminal is **discarded** before the next round
prompts: the screen it drew, the screen it was *not* showing (a
full-screen program's alternate screen, which no erase sequence written to
the console can reach), a remote emulator's saved scrollback, and the
keystrokes it typed ahead but never read — which could otherwise be
delivered to the next user's prompt as if they had typed them. The read
line discipline returns to cooked, so the next round starts from the
interactive default however the last session left it.

One call does all of it (`terminal_purge`, see
[Syscalls](../architecture/syscalls.md)); `login` holds both halves of the
console authority it requires, and the kernel does the discarding, so the
login never depends on a terminal honouring an escape sequence. It happens
on **every** session boundary — a clean exit, a session refused at load,
one that never started — because in each case the terminal is about to be
offered to whoever is there next. A merely *rejected credential* is not a
session boundary: nothing ran, so nothing is discarded and the failed
attempt keeps the login box it is drawing on. A terminal that refuses the
discard is reported by the console, not by `login`, which re-prompts
regardless.

## No information leak

The `Authenticator` returns the **same** error whether the account is
unknown or the password is wrong, and `login` never inspects the cause: a
failed attempt is always reported to the user as the running
`N failed attempts` count under the login box (rendered in red), so the
prompt cannot be used to probe for valid usernames.

The credential buffers are **caller-provided stack arrays**
(`INPUT_LINE_MAX`, 512 bytes — a validation bound) that `Credentials`
borrows `&str` slices of: the view writes each keystroke straight into
them, so no copy of a credential ever lives on the heap. `Login` validates
each filled line as UTF-8 itself — line noise fails closed as a console
error, never reaching the authenticator — and zeroes the password buffer
after every attempt, success or failure; the password is never logged.

## Capability handoff

A successful authentication resolves to an `AuthenticatedUser` carrying the
`(uid, primary gid, supplementary gids, capability grants)` tuple. The
`capabilities` field is the user's grant **ceiling**; `login` passes it
verbatim to the `SessionLauncher`, which drops to that identity and execs
the shell or window manager. The loader intersects the ceiling with the
launched binary's signed manifest request at exec time. `login` never
widens it: there is no ambient authority to widen it with.

## The seams

The operations that touch the outside world are injected, mirroring
[`init`](init.md)'s `Spawner`/`Reaper` split:

- `LoginView` — presents the login screen and reads the username and the
  (never-rendered) password; the machine drives
  it through semantic calls (`round_begin`, `note_failure`,
  `session_handoff`, `session_ended`), never raw terminal writes. A
  terminal resize is
  never taken for a keystroke: the page is re-laid-out and the box
  re-centred on the new size, and the field under edit is kept whole.
  `session_handoff` gives the terminal to the launched session and
  `session_ended` takes it back, discarding everything the session left on
  it.
- `Authenticator::authenticate(&Credentials) -> Result<AuthenticatedUser, Errno>`
  — verifies credentials against `kernel/sec` and the credential store.
- `SessionLauncher::launch(&AuthenticatedUser, SessionKind) -> Result<SessionOutcome, Errno>`
  — starts the chosen session under the user's identity and blocks until
  it ends.
- `ElevateLauncher::run_as(program, argv, uid) -> Result<i32, Errno>` — runs
  one re-authenticated elevated command as the target account and returns its
  exit code; `handle_elevate_request` drives it from the elevation broker
  (`plans/CAPABILITY_USE.md` CU5). Its siblings are `launch_as`, which starts
  the program and answers its pid without waiting, `capture_as`, which
  runs it with its standard output and standard error bound to one pipe the
  launcher owns and answers what it wrote, and `launch_wired_as`, which starts it over two
  pipes whose other ends it hands the requester and answers what the
  requester takes them up by.

On a running kernel these are syscall- and `kernel/sec`-backed; in tests
they are in-memory fixtures. Splitting the seams from the state machine
keeps the security-relevant policy independent of kernel plumbing and
exhaustively testable.

## The production authenticator (`UsersAuthenticator`)

`auth::UsersAuthenticator` is the shipped `Authenticator`: it wraps a
parsed [`tairix-users`](../lib/users.md) database — the
`/System/Security/Users` text — and delegates the whole verification to
`UsersDb::authenticate` (PBKDF2-HMAC-SHA256 through `lib/crypto`,
constant-time hash comparison, and a timing-equalised refusal for unknown
or locked accounts). Every refusal is mapped to the same
`Errno::PermissionDenied`, and a success is mapped to the
`AuthenticatedUser` identity tuple straight from the matched record —
including the user's **shell of choice**, which the `SessionLauncher`
launches as the text session. The graphical round verifies through the
same seam, so a login screen's `Authenticate` and the text prompt cannot
adjudicate differently.

A round wires `auth::LiveAuthenticator` around it: each attempt — a
sign-in, the lock screen's, every elevation's — is verified against the
database as it stands then, and each password that verifies is offered to the
kernel as its NT hash through the `HashOffer` seam (`ntlm_capture` in the
`Run` binary), with the digest of the record it matched. The kernel keeps it
only for an active account whose SMB sign-in waits for one and whose record is
still that one (`plans/SHARING.md` §2.3); a refused offer is logged
(`NT_HASH_OFFER_REFUSED`). The elevation broker's `VerifyAccount` request
re-authenticates a named account and runs nothing, metered and charged as a
`Run` naming the account is: how Settings captures an account's hash at once
when an administrator turns its SMB sign-in on.

## The `Run` binary (`/System/Services/login.app/Run`)

`src/run.rs` is the shipped login service — the pure-Rust (`tairix-rt`)
program PID 1 `init`'s `session` directive launches and supervises
(`plans/PI.md` P11). It wires the real seams:

- **`LoginView`** as the full-screen curses view (`view::CursesView`)
  over the inherited standard streams: rendered bytes
  to fd 1, keystrokes from fd 0, drawn through the one `lib/curses`
  screen model. The page shows whoever is at the
  console *which system they are logging in to*: a white-on-blue top bar
  with the machine name, OS version, and the wall-clock time; the
  cyan-bordered `TAIRiX Login` box in the middle carrying the `Username:`
  prompt (which becomes `Password:`); a red, running `N failed attempts`
  line beneath the box that accumulates until a session launches; and a
  white-on-blue bottom bar with the memory in use, task count, logged-in
  users, and the 1/5/15-minute load averages — queried live from
  `sysinfod` (`SYSTEM_IDENTITY`, `KERNEL_MEMORY_STATS` under login's
  `CAP_SYSINFO_KERNEL`, and the ungated `LOAD_AVERAGE`) and the kernel
  wall clock. A refused or unavailable figure renders as a `--`
  placeholder and never blocks a login. While the
  prompt sits idle the bars refresh every five seconds: the field read
  waits with the `stream_read` timeout — a kernel park with a one-shot
  deadline, never a poll — and each elapsed bound re-queries the figures
  and repaints. The view selects the
  raw (echo-off) discipline with `stream_input_mode`
  (`tairix_rt::set_input_mode`) for the whole page: it echoes the
  username into the box itself (bounded at the account format's
  `MAX_USERNAME_LEN`, 32, so the field can never overflow its one-line
  box — an over-long line is refused whole, never truncated), renders
  the shared `[input active...]` marker (`tairix_vt::secret`) in place of
  every hidden field's text — its dots animated by the shared
  `SecretIndicator` timer cadence (one frame per second, freezing after
  the bounded window with no input), never by a keystroke, so the
  operator sees input is live while the marker reveals nothing about how
  much was typed —
  and **refuses** the password read outright if raw mode cannot be
  selected: a credential must never be rendered. On
  session launch it leaves the alternate screen and restores the cooked
  discipline; the next round re-enters it.
- **`UsersAuthenticator`** over the database obtained through the
  capability-gated `users_db_read` syscall (`CAP_USERS_READ`, see
  [`architecture/syscalls.md`](../architecture/syscalls.md)) and re-parsed
  with the fail-closed `tairix-users` parser. `tairix_login::supervise`
  classifies each read into one of three states and acts on it **before
  every round** (never a once-read cache):
  - **Pending** (`Errno::WouldBlock`) — the root is still being mounted.
    Under design B (`plans/PI.md` P11) `init` spawns `login` *before* the
    in-kernel root-unlock kthread mounts the root, and for an encrypted root
    that kthread prompts for its passphrase on the **same** console. So while
    the read is pending `login` **parks** in the bounded `users_db_wait`
    syscall and does
    **not** print `Username:` — the unlock owns the console until it
    resolves, so the two prompts never draw over each other and `login`
    cannot steal the passphrase keystrokes (the kernel also gates
    console-0 *input* from `login` until then). The kernel takes the task
    off the run queue and wakes it when the unlock resolves; it is never a
    busy spin. The instant the unlock
    resolves — a database installed **or** a fail-closed give-up — the
    kernel hands console 0 back to `login`: it opens the console-0 input
    gate, arms the UART receive interrupt, and resolves the pending
    `users_db_read`, so the keyboard and serial `login` both receive input
    again. That release is bound to the unlock resolving on *every* outcome
    (the `on_resolved` callback of `unlock_root_disk_interactively`), so a
    successful unlock can never leave the console latched shut behind a
    mounted root.
  - **Present** — a delivered, valid database wires `UsersAuthenticator`
    for the round; `login` authenticates against it. Because the read
    happens per round, the database the unlock installs *after* `login`
    started is picked up by the next round.
  - **Absent** — the unlock resolved with no database (an installer image,
    or an unlock that gave up). A **deny-all** authenticator is wired: the
    prompt stays up and every attempt is refused, never an invented
    account. A graphical round then offers no accounts at all, which is the
    honest answer — nothing could authenticate either.
- **`SessionLauncher`** over the `spawn`/`wait` syscalls: the chosen
  session's program — the record's shell of choice for a text session,
  the desktop session component
  (`tairix_abi::DESKTOP_RUN_PATH`, `/System/Components/desktop.app/Run`)
  for a graphical one
  (`session_program`, one mapping defined beside `SessionKind`) — is
  spawned **as the authenticated user** and supervised;
  its exit code closes the session. The session environment
  (`session_environment`) carries the identity- and locale-bearing variables a
  POSIX login sets, plus `tairix_abi::ENV_SHOWN_NAME` — the account's *shown*
  name beside its login name, because a graphical session names and marks the
  account on screen and must do so exactly as this screen just did, and it
  holds no account database of its own to look the name up in.
  Login holds `CAP_SPAWN_AS_USER` and
  starts the program through the uid-switching spawn with the session
  environment, in the account's home — resolved as the account, which may
  search it where login may not, so a session whose home cannot be entered
  starts at the root instead, its `PWD` saying so and the refusal stated on
  login's console and recorded as `SESSION_HOME_REFUSED` (10036) — in a
  session of its own, so the kernel resolves the user's full credential (uid,
  primary gid, supplementary groups) from the authoritative identity
  table and snapshots it onto the child — privilege only ever switches
  user at process creation, never by a running process mutating its own
  identity (there is no setuid-self). The child
  still receives only its own manifest request intersected with the
  account ceiling — the desktop session's
  `CAP_DISPLAY`/`CAP_INPUT_READ`/`CAP_SHM` are its manifest's, admitted
  because the session baseline carries the graphical class; the
  spawn-as-user switch sets the child's *identity*, not its capabilities.
- **The graphical-availability probe** (`plans/DISPLAY.md` D7d),
  described above. Its bundle reads go through the secured VFS — login's
  one filesystem code path, and the reason its manifest carries
  `CAP_FS_ACCESS`; credentials still flow only through the gated
  `users_db_read` syscall.
- **The `session-v1` broker**, bound at startup and served on the same
  wait-set that supervises the round's child. `handle_session_request` is
  a pure function over injected seams, exactly like the elevation broker,
  so every branch of the gate is host-tested and the `Run` binary owns
  only the receive-decide-reply loop and the syscall-backed seams. The
  receive is non-blocking: the wait-set also supervises a child, so a wake
  whose queued call was cancelled must not park the loop.
- **The elevation broker** (`plans/CAPABILITY_USE.md` CU5): at startup
  login binds its console's reserved elevation call endpoint
  (`tairix_abi::elevate::elevate_endpoint` over its own kernel-attested
  `Origin::console`; the reserved id needs login's
  `CAP_IPC_BIND_PRIVILEGED`, so a squatter can never claim it). While a
  session runs, the supervision wait is a kernel wait-set multiplexing the
  shell child (`WaitSourceKind::Child`) with the endpoint: an
  `elevate <user> <program> [argument ...]` request from the session's
  shell is placement-checked against the caller's attested console, decoded
  fail-closed, **re-authenticated with the same authenticator as the
  prompt** (refusals indistinguishable), and its program spawned as the
  target account with the request's argument vector — in the requester's own
  session, so it ends with the session that asked for it — and reaped while
  the shell blocks in its `ipc_call`; the request buffer is zeroed on every
  path (it carries the offered password). A malformed or over-long vector
  is refused at the decode, before an attempt is spent against the named
  account, and the audit records how many arguments there were and never
  what they said — the broker hands them over without interpreting them,
  so it cannot know which one is a secret. A graphical caller posts the non-blocking `Launch` form
  instead, so the started program is login's child to reap on its own
  loop; its `stderr` is login's console, invisible behind the desktop, so
  an abnormal exit is audited (`LAUNCH_ENDED_ABNORMALLY`) rather than lost.
  A caller that must **show** what an elevated run printed posts the
  `Capture` form: the same re-authentication, the same signed load gate,
  the same run-as-uid and the same audit, but the child's standard output
  is bound to a pipe the broker owns rather than the caller's console, its
  standard input is closed, and the reply carries the drained bytes beside
  the exit code. The relay is bounded by `ELEVATE_MAX_OUTPUT` and a run
  that prints more is answered `Overran` with *no* bytes, so a prefix can
  never be read as the whole; the audit records how many bytes were
  relayed and never what they were. It is a separate request form rather
  than a flag on `Run` because relaying a program's output to an
  unprivileged caller is a new information flow and is meant to be visible
  as one at the call site. It widens no authority: the caller must still
  offer the target account's password, and an account that can be
  re-authenticated could already be given a shell through `Launch` — what
  the ceiling bounds is the volume of relayed bytes, not their secrecy.
  The broker drains the pipe to end of stream *before* it reaps, because a
  child that fills the pipe blocks until it is emptied and a reaper that
  waited first would never empty it.
  A caller that must speak a protocol to the program posts the
  `LaunchWired` form, which starts the screen recorder
  (`tairix_abi::recorder_ipc::RECORDER_RUN_PATH`) and refuses every other
  program before an attempt is spent. After the same meter,
  re-authentication and authority check, the broker spawns it over two fresh
  pipes (`tairix_rt::spawn_piped`, its standard error closed) as the account
  that allowed it, in the requester's own login session — so the seat the
  audio service checks the desktop's sound against is the requester's —
  reads the child's instance with `child_origin`, and hands the requester its
  ends of the pipes with `fd_grant`, naming the requester's attested
  instance; login's `CAP_FS_ACCESS` is that call's gate, and login closes its
  own copies once the delegations hold them. The reply carries the two
  handles and the instance, and the requester redeems the ends. The child is
  login's, reaped as a launched one is; it ends when its pipes close, and its
  end, however it came, is recorded (`WIRED_ENDED`). A child whose hand-over
  failed, or whose reply never reached the requester, is ended at once.
  **Who may allow a program.** An account may allow one only when every
  capability the program's signed manifest requests lies within the
  account's ceiling; the broker reads the manifest itself (bounded, under
  login's own identity) through the same request reader the load gate
  uses. A `Run`, `Capture`, `Launch` or `LaunchWired` for an account that may not is
  refused exactly as a wrong password is — the same `PermissionDenied`, and
  the same charge to the budget — so the reply never says the password was
  right; the audit records the true cause. A program with no readable
  manifest is refused before any attempt is spent. An account still
  cooling down is answered `Cooling` and nothing about it is checked.
  **Who is told.** `Authorisers` lists the accounts that may allow a
  program to one caller only: the desktop session presenting on this
  console, recognised by the presenting session's uid *and* the desktop
  bundle's identity under login's own publisher, and only for a program in
  a read-only system store. It answers whether the caller's own account may
  (that account then leads the page) and pages the others by shown and
  login name, never by ceiling; every answer is audited
  (`AUTHORISERS_SENT`, `AUTHORISERS_REFUSED`). Elevation serialises per
  console (endpoint capacity 1) and a login that cannot bind a rendezvous
  audits `ELEVATE_UNAVAILABLE` and runs broker-less sessions — requests
  then fail closed at the missing endpoint.

Each finished session or exhausted attempt budget loops back to a fresh
prompt; a dead console exits fail-closed and `init` relaunches login. Login's
audit records are emitted as terse lines on fd 2 until a userland audit
transport exists.

## Audit events

`login` owns the reserved `EventId` range `10000..11000`. The numeric
values are stable: once shipped they are never re-used or renumbered,
because external audit-log consumers key off them. 10010 and 10011, once
the font service's, are retired.

| Id    | Constant                | Level | Meaning                                          |
|-------|-------------------------|-------|--------------------------------------------------|
| 10001 | `SESSION_STARTED`       | Info  | a user authenticated and a session was launched  |
| 10002 | `AUTH_FAILED`           | Warn  | an authentication attempt was rejected           |
| 10003 | `LOCKED_OUT`            | Error | the attempt budget was exhausted; nothing started |
| 10004 | `SESSION_ENDED`         | Info  | a launched session returned, or one switched away from was found to have ended |
| 10005 | `SESSION_LAUNCH_FAILED` | Error/Warn | a user authenticated but their session would not start (`Warn` from the graphical round) |
| 10006 | `CONSOLE_ERROR`         | Error | the controlling terminal could not be read/written |
| 10007 | `ELEVATE_GRANTED`       | Info  | an elevation re-authenticated and its command ran to completion |
| 10008 | `ELEVATE_REFUSED`       | Warn  | an elevation was refused (cause audited, never disclosed) |
| 10009 | `ELEVATE_UNAVAILABLE`   | Warn  | no elevation rendezvous could be bound; sessions run broker-less |
| 10012 | `VERIFY_GRANTED`        | Info  | a `Verify` request re-authenticated its own attested account; nothing ran |
| 10013 | `VERIFY_REFUSED`        | Warn  | a `Verify` request was refused (cause audited, never disclosed) |
| 10014 | `SESSION_AUTH_GRANTED`  | Info  | a `session-v1` authentication succeeded; nothing started yet |
| 10015 | `SESSION_AUTH_REFUSED`  | Warn  | a `session-v1` authentication was refused, or the account was cooling down |
| 10016 | `SESSION_REQUEST_REFUSED` | Warn | a `session-v1` request was not served: wrong caller, wrong console, or a frame that would not decode |
| 10017 | `SESSION_ACCOUNTS_SENT` | Info  | an account page was disclosed to the login screen |
| 10018 | `SESSION_ENDPOINT_UNAVAILABLE` | Warn | `session-v1` could not be bound; every round uses the text login |
| 10019 | `GREETER_FAILED`        | Warn  | a login screen exited with no accepted verdict; a fresh one is started |
| 10020 | `GREETER_DEGRADED`      | Warn  | consecutive login-screen failures spent the round's budget; the text login runs |
| 10021 | `SESSION_RESUMED`       | Info  | an existing desktop session was woken to the foreground instead of a second one being started |
| 10022 | `SESSION_BACKGROUNDED`  | Info  | the presenting session stepped aside and stays resumable |
| 10023 | `SESSION_ENDED_ON_EXIT` | Info/Warn | a live session was told to end because the authority is exiting (`Warn` when the wake could not be delivered) |
| 10024 | `LAUNCH_GRANTED`        | Info  | a `Launch` request re-authenticated and its program was started; no exit code is known yet |
| 10025 | `LAUNCH_REFUSED`        | Warn  | a `Launch` request was refused (cause audited, never disclosed) |
| 10026 | `LAUNCH_ENDED_ABNORMALLY` | Warn | a program started for a `Launch` request exited non-zero; a reserved load-failure status is named in words, any other code stated as the number |
| 10027 | `CAPTURE_GRANTED`       | Info  | a `Capture` request re-authenticated and its run's output was relayed; the record states how many bytes, never what they were |
| 10028 | `CAPTURE_REFUSED`       | Warn  | a `Capture` request was refused (cause audited, never disclosed) |
| 10029 | `ROUND_CHOSEN`          | Info  | a round chose its login: graphical, or text and why a graphical one was not offered |
| 10030 | `TEXT_ROUND_SUPERSEDED` | Info  | an untouched text prompt gave way to the graphical login that became available |
| 10031 | `TEXT_ROUND_UNWATCHED`  | Warn  | the text prompt could not watch for a graphical login; only the next round offers one |
| 10032 | `ZONE_STORE_WITHHELD`   | Warn  | the login screen asked for the zone store and none was delegated; the record names the error |
| 10033 | `AUTHORISERS_SENT`      | Info  | the presenting desktop was told which accounts may allow a system program: the program, whether its own account may, and how many may |
| 10034 | `AUTHORISERS_REFUSED`   | Warn  | a listing of who may allow a program was withheld: another caller, a program outside the system stores, or an unreadable manifest |
| 10035 | `AUTH_COOLING`          | Warn  | a text-prompt name was still cooling down; its password was neither asked for nor checked |
| 10036 | `SESSION_HOME_REFUSED`  | Warn  | a session's home could not be entered as its account, so the session started at the root; the refusal is recorded |
| 10037 | `WIRED_GRANTED`         | Info  | a `LaunchWired` request re-authenticated and the recorder was started as the account, its pipes handed to the requester |
| 10038 | `WIRED_REFUSED`         | Warn  | a `LaunchWired` request was refused: another program, a failed re-authentication or authority check (cause audited, never disclosed), or a hand-over that failed |
| 10039 | `WIRED_ENDED`           | Info/Warn | a program started for a `LaunchWired` request ended, however it ended (`Warn` when not cleanly); a reserved load-failure status is named in words |
| 10040 | `ACCOUNT_VERIFIED`      | Info  | a `VerifyAccount` request re-authenticated the account it named; nothing ran |
| 10041 | `ACCOUNT_VERIFY_REFUSED` | Warn | a `VerifyAccount` request was refused, or its account was cooling down (cause audited, never disclosed) |
| 10042 | `NT_HASH_OFFER_REFUSED` | Warn  | the kernel refused a verified password's NT hash; the account's SMB sign-in stays waiting |

A refusal record names the account offered and the attested uid, never the
offered secret, and never *which* credential fault it was: refusals stay
indistinguishable even to a reader comparing audit entries. A cooldown is
recorded as one (`cause` of `cooling down`, `retry_after_s`), and an account
that authenticated but may not allow the program as that, because both are
decisions an administrator needs to see.

## Tests

`cargo test -p tairix-login` drives the state machine against an in-memory
`LoginView`/`Authenticator`/`SessionLauncher` and a recording log sink,
covering a successful text login, a configured text session launching the
shell even when a graphical session is available, the graphical default
starting the desktop (and degrading to text when headless),
wrong-password retry then success, the fail-closed lockout and zero-budget
paths, a dead console, and a refused session launch — plus the
`EventId` range and uniqueness invariants, the
numeric audit-field formatter, and the `UsersAuthenticator` (full identity
mapping on success; one uniform refusal for a wrong password, an unknown
user, a locked account, and empty credentials). The `supervise` loop is
covered too: that `login` **waits without prompting** while the read is
pending and then authenticates once the database is installed
(`login_waits_while_pending_then_authenticates_once_installed`), that an
absent database prompts deny-all without waiting
(`an_absent_database_prompts_deny_all_without_waiting`), that a database
installed after the process started is picked up by a later round
(`the_users_database_is_reloaded_before_each_round`), and that a dead
console returns after one round rather than spinning.

The graphical half is covered to the same depth. `handle_session_request`
is driven over every branch of its gate — a foreign console, a caller that
is not the greeter, an unattested caller, an undecodable frame, a page
walk, a wrong password, a cooling-down account, and each `Background`
refusal — asserting both the reply bytes and the audited event id. The
budget's schedule, its eviction rule and its full-table behaviour are
pinned by their own tests, as are the session table's invariant (at most
one foreground entry, re-asserted after every mutation), switch-away,
switch-back, logout, a background session that dies, two accounts
alternating, and the newest-first exit drain including an undeliverable
wake. The wire itself round-trips and fail-closed-decodes in `lib/abi` and
is hammered by its fuzz harness (`cargo xtask fuzz`, target
`tairix-abi/fuzz_decode`), and the greeter's own suite wires its client
seam straight to this broker, so the two halves of the protocol are proven
against each other rather than each against its own mock.

Which store a refusal describes is pinned by its own tests: only
`NotImplemented` reads as an unreachable volume, every other refusal as a
reachable store holding nothing, and a never-configured machine therefore
resolves to `graphical`.

A host test can only prove the policy, never that the machine feeds it the
truth, so the default is also proven on a real boot. The QEMU vertical
`tairix-test-greeter-default-qemu-aarch64` boots the aarch64 `virt` board
with a display and the signed driver bundles on a disk carrying the
**standard** application store — no planted `os.loginType`, the state a
fresh installation boots in — types the unlock passphrase and nothing
else, and passes only on three witnesses: the kernel's records that it loaded
the greeter's bundle and that the greeter took the screen, then the display
service's of the first frame its display took. No account is typed and no
`desktop` command is issued, so the login screen can only be login's own choice.
A second load of the bundle fails it: the first is the one `login` asks for ahead
of the start, and one more would mean that head start had been thrown away. It is
the sibling of the autoload
verticals, which plant `os.loginType text` because their scripts drive a
shell.
