# Graphical login screen (`userland/session/greeter`)

`greeter.app` is the screen TAIRiX puts up to ask who is at the machine. It
owns the seat, paints the shared authentication surface, and relays what was
typed to the [session authority](login.md) — which is where every decision
is made. The installed binary lives at `/System/Services/greeter.app/Run`,
and the authority spawns it as the dedicated `greeter` service account
(uid 16, primary group `services`).

**The greeter draws and types; the authority decides.** They are two
processes because the greeter links the whole drawing stack, while the
authority holds the two most dangerous grants on the machine — the one that
reads the user database and the one that starts a process as another user.
Folding the drawing stack into the authority would put a large rendering
surface inside the one process that can mint any user's identity.

The crate is `no_std` (with `alloc`), has no `unsafe` outside the `Run`
binary's one documented frame mapping, and depends only on audited `lib/*`
crates, so it links no kernel, driver, or `userland/gui/*` crate. What a
screen-authentication surface *is* — the panel, the masked field, the
chooser, the geometry, the cooldown display — belongs to
[`tairix-greeter`](../lib/greeter.md), which the desktop's screen lock
composes too; this service is one of that engine's two embedders and adds
only a seat, frames, an account list, and a channel to the authority.

## Capabilities, and why they stop there

The signed `AppInfo` requests exactly five, and the `greeter` account's
ceiling in [`lib/users`](../lib/users.md) grants exactly the same five, so
the intersection the loader takes cannot be wider than this list:

| Capability | Why |
|---|---|
| `CAP_DISPLAY` | hold the seat's exclusive revocable lease, configure the display service, and switch the display off while the screen sleeps |
| `CAP_INPUT_READ` | drain the owned seat's keyboard, pointer and touch channels |
| `CAP_SHM` | map the frames the display's driver allocated for the screen, so frames never cross the IPC |
| `CAP_CONSOLE_WRITE` | state an abnormal exit's reason on `stderr` |
| `CAP_LOG_EMIT` | its own audit records |

What it does **not** hold is the point of the design, and the account
ceiling's own tests pin each absence:

- **No `CAP_USERS_READ`.** It never sees a credential store. Everything it
  knows about the machine's accounts is what the authority chose to publish
  — a display name, a login name, and whether that account already has a
  live session — and it learns nothing at all about a secret beyond one of
  three answers.
- **No `CAP_FS_ACCESS`.** The ribbon behind the column is drawn rather than
  loaded, and the theme, the pointer and the text all come from built-in
  sets or other services. The one file it reads, the zone store its clock
  tells the time by, arrives as a read-only delegation the authority mints
  it (`SessionRequest::ZoneStore`), so it can open no file itself.
- **No `CAP_PROC_SPAWN`, `CAP_SPAWN_AS_USER` or `CAP_SANDBOX_SPAWN`.** It
  decodes no untrusted image, so it starts no process of any kind: it cannot
  start the session it is authenticating for, and can never choose *which*
  program runs as the authenticated user. The authority starts that on its
  own loop.
- **No `CAP_IPC_BIND_PRIVILEGED`.** It serves nothing and binds no reserved
  rendezvous; it is only ever a *client* of the session and display
  endpoints.

Compromising it therefore yields a screen, not an account.

## Bring-up

`login` has the font service up by the time this screen starts at boot
([login](login.md)). It is asked for at once all the same, on a thread of its own
(`tairix_font::prepare`), so one that has ended since starts beside everything below.

1. **Wait on standard input to be called to the screen**
   (`tairix_display::called_to_the_screen`). The login service calls once nobody
   else holds the screen, and closes the pipe to let the program go instead.
2. **Acquire the boot seat's exclusive lease**, which the login service gave this
   process as it started it. A seat it was not given, or lost since, means there is
   no screen to own.
3. **Query the display's output** and size the scan-out from it. With no
   output connected the greeter parks on the display's output announcement
   until one arrives. The zone store is read and the pointer drawn meanwhile,
   each on a thread of its own (`tairix_window::app::ReadAhead`), for neither
   needs the screen.
4. **Take the frames the display allocates** for it
   (`tairix_display::establish_display`), mapping each one the driver
   grants, so a frame is presented by naming a buffer rather than copying
   pixels through IPC.
5. **Page the offerable accounts** off the authority's `session-v1`
   endpoint into chooser tiles. The walk is bounded three ways — by the
   `total` the first page announced, by a ceiling of eight pages' worth of
   tiles, and by the offset having to advance every round — because the
   authority's answer is input like any other; a page that repeats an
   offset, overruns the total, or never says it is last ends the walk
   rather than spinning.
6. **Start the authority's worker**, the thread every offered secret goes to
   the session authority on, and add its wake to the wait set. The authority
   derives a key from every secret on purpose — about a second on a Pi 4 — so
   the screen asks and goes on drawing; the answer wakes the loop, which
   adopts it. A kernel that grants no thread, or no way to wait on its wake,
   leaves each check on the screen's own thread, audited `AUTHORITY_ON_LOOP`:
   the screen then pauses for every answer, slower and never wrong.
7. **Raise the ribbon of light** behind the column, painted whole once.
8. **Open**: put the chrome up and begin the entry fade, so the first frame
   the display receives is full black.
9. **Paint that frame** and audit `SCREEN_READY`.
10. **Park**, which uncovers the chooser out of the black.

The output can move while the screen is up (`plans/DISPLAY.md` D12): the
greeter parks on its announcement beside the seat's input. With no output it
presents nothing; with one, frames are established afresh — the output may
be a new sink, or a restarted display service holding none of the old ones —
and a new mode rebuilds the screen in place, keeping the account chosen and
anything typed, and painting the whole of it. A new configuration lights the
display, so a screen that had put it to sleep counts as awake again, and puts
it back to sleep at once if its idle wait is up.

A verified secret fades the screen to black and then exits `0`, which also
releases the seat: the authority is watching for that exit, and calls the desktop
it started with the verdict to the screen ([the graphical
round](./login.md#the-graphical-round)). Exiting rather than lingering is
deliberate — the seat
hand-off then has one mechanism (the kernel's reclaim on exit), no lease
transfer is needed, and a login screen cannot hold the screen behind a
running desktop. The release is owner-checked on every exit path, and a lease
already lost refuses with a typed error that is ignored rather than
escalated.

## How a frame reaches the display

The screen keeps no frame of its own. What a round owes is drawn straight into
the frame the display scans next (`Presenter::present_drawn`), together with
whatever that frame missed while another was shown, so nothing is drawn once and
copied after. A display still reading its last frame is shown the next once that
latches, and one whose device did not answer in time, or is behind, is asked
again a frame later, then less and less often, down to once a second. Nothing is
drawn for it before then, and what changed meanwhile stays owed, the ribbon's
strips among it.

A fade is the strength that frame is *shown* at. A display whose layers take an
opacity (`AccelCaps::per_layer_opacity`) is told a new one at each step, and no
pixel is drawn or moved for it; only what really changed meanwhile is — the
ribbon behind a screen still arriving, a marker's dots. Any other display is
drawn the whole screen dimmed at every step, and so is one that states an
opacity and then refuses the stack. Either way the pointer dims with the screen
it lies on. The black such a screen arrives out of, leaves into and sleeps on is
the same thing at no strength at all, laid down without reading what it hides.

## The fade in from black

The screen this process inherits is black — cleared by the seat hand-over
from whichever session released it, or, at first boot, showing the kernel
text console. So the chooser does not snap on: `LoginScreen::open` begins the
surface's entry fade before anything is shown, which makes the first frame full
black and lets the chooser appear out of it as the park loop runs. Nothing else is
needed for it — `refresh` steps the veil and `park_timeout` folds its next
frame, exactly as for every other animation — and under reduced motion the
fade is over before it begins, so the screen simply opens on the chooser.

Only the *leaving* direction is modal. An arriving screen answers input and
draws its pointer as usual: a user may pick an account and start typing
while it is still appearing. A secret accepted mid-arrival leaves from the
strength the veil had reached, so the screen never brightens before it
darkens.

## The fade to black

Because the desktop cannot appear until this process is gone, the handover is
seamless only if the screen is *already* black when it does: the surface's
veil is run to completion **before** the exit, and the desktop reveals from
black over the same second.

The loop that presents it is bounded and total, because it is a cosmetic step
on a decision already made and may never strand a successful login. It starts
the veil, parks for each frame the timeline asks for, presents, and stops as
soon as the veil has arrived. A frame budget derived from the theme's own
duration caps it, so even a clock that stopped leaves; a seat that stops
delivering or a wait that fails returns at once; a refused present is ignored
exactly as on any other frame. Every one of those paths still exits `0`.

The seat is drained each round but no key or press is applied — unread input
reads ready forever and would spin the park, and a keystroke must not re-open a
prompt whose answer is already accepted. The pointer goes on following the hand
and fades with the screen. Under reduced motion the duration is zero, so the
screen is black in one frame and leaves on it.

## How it parks

There is one wait set, holding the seat's input, and its timeout is the
*next* thing that actually needs doing: the instant the clock's zone next
turns its minute (`Zone::next_minute`, a change of offset included), the
moment a counting-down lockout's shown second turns over, the next frame
of a running animation or of the ribbon, the next asking of a display whose
device did not answer, or the moment the display is owed its sleep, whichever
is nearer. Under reduced motion, with no lockout running, that leaves one wake a
minute for the clock and the one the sleep is owed at; a sleeping screen whose
display took its black has no timeout at all, arms no timer, and takes no
interrupt. With no monitor there is nobody to draw for: the screen paints and
paces nothing, and wakes once, half an hour after the last input, to erase what
was typed. There is no poll loop and no yield.

The surface animates four things — the chooser's selection mark, the travel
between the chooser and the secret prompt, a shake on a refusal, and the veil
that covers and uncovers the whole screen — and reports the soonest frame any
of them needs as one deadline. The veil is one animation run in both
directions, not two: the screen arrives out of black and leaves into it over
the same span. Every duration is theme data
([`lib/greeter`](../lib/greeter.md#motion) has the design); a reduced-motion
theme makes all four instant, asks for no frames, and leaves the idle timeout
exactly as it is.

A wake that finds nothing changed presents nothing, and every repaint
presents only the damage rectangle the surface reported — the field for a
keystroke, the panel for a verdict, the chrome band for a clock tick — so a
keystroke uploads a small rectangle rather than a screen.

A wake also drains a whole burst before it draws. Every waiting keyboard,
pointer and touch record is applied and only *owes* the frame what it
changed; the round's clock, lockout and ribbon steps owe theirs too, and the
round then paints the surface at most once, draws what is owed once, and
calls the display once, because a paint is a whole
surface, a present is a round trip to the display service, and a moving
mouse or a repeating key delivers records far faster than a screen
refreshes. Each change keeps its own rectangle, and the call names up to eight
of them (`DamageList::fitted`, merging the pair that over-covers least beyond
that), so changes far apart — the ribbon's strips across the screen, a
field and a clock — present as themselves rather than as the box between
them. A round that changed nothing calls nothing; a verified secret stops the
drain there and then, and what the records before it changed is on the fade's
first frame.

## The pointer

The seat reports *relative* motion, so the screen keeps the running position
and holds it inside the frame, and hands the surface the absolute position it
hit-tests. One seat report expands to at most two surface events (a button is
a move **and** a transition) and they are drawn as one frame, not two.

Touch reaches the screen through the seat's gesture recogniser
([`tairix-touch`](../lib/touch.md)) at its default settings — no user is
signed in to have chosen others — so a touchpad moves and taps as it does on
the desktop and a touchscreen puts the pointer where it is touched, pressing
once the finger moves or rests. Its gestures take the same path as a mouse's
reports; a scroll or a pinch finds nothing on the authentication surface to
act on. Every wake drains the touch channel after the keyboard and the
pointer, acts on a touch whose deadline has passed once every queued frame is
read, and folds the recogniser's next deadline into the park.

The pointer is also drawn, which is what makes it usable: the built-in
`Arrow` from [`lib/cursor`](../desktop/cursors.md) is rasterised **once** at
start-up for the active UI scale, and it is **laid over the surface as
the frame is composed** rather than painted into it, so it is on top of
everything the surface drew and the pixels beneath it are still there when
it moves off them. Motion presents the union of the cursor's old and new
rectangles clipped to the screen — never a whole-screen present for a mouse
move, and never a cursor left painted where it no longer is — and motion the
screen edge swallows presents nothing at all. Placement is
`tairix_cursor::PlacedCursor`, the same type the compositor draws its
pointer with; a login screen may not depend on the window manager, so the
placement lives in `lib/cursor` and there is one definition of it.

Keeping the cursor out of the surface is what makes a moving mouse cheap.
The painted surface is kept between frames and painted again only when its own
content changes — a keystroke, a verdict, a countdown, a clock tick, a
chooser tile taking the focus, a ribbon being raised — so a report that
slides the pointer over an unchanged screen re-composes a cursor-sized patch
of pixels that already exist and paints nothing. Motion that does change
something pays exactly one paint for the
report, never one per surface event it expanded into.

The **buffer** is kept too, not just its contents: a paint writes every pixel,
so it is painted in place rather than allocated afresh. An animated frame would
otherwise map, zero and unmap a screenful of pixels to draw the same picture
one step on.

## The top of the screen

The column is centred on the screen, and one row of chrome runs along the top
of it, at the icon bar's clock size and in the muted ink:

- **Top left**, `TAIRiX 0.0.0 (lovelace)`: the OS version and host name from
  the System Information identity, which any process may read. A machine with
  no name shows the version alone; an unreachable service leaves `TAIRiX`.
- **Top right**, `Wednesday 30 September 2026 14:05`: the wall clock in the
  zone store's own zone, the day written out by `lib/fsmeta`'s shared calendar
  and the time as the store's own region writes it (`lib/tz`'s `CivilClock`),
  since nobody has signed in to choose another. The store is read once, at
  start, through the authority's delegation; UTC where none is delegated or it
  cannot be read (event 19012). A machine holding no trusted time shows none.

Both are rebuilt only when the minute turns. The machine's network address is
not shown: reading it takes authority the greeter does not hold, and nothing
would tell it when the address changed.

## The ribbon behind the column

The screen stands over the ribbon of light the minimal-clock screensaver
draws: the one scene in [`lib/ribbon`](../lib/ribbon.md), since the greeter
may not reach into the desktop session for it. It is its own layer — a
screen-sized surface repainted only in the strips a frame moved — and the
painted surface is `Backdrop::Scene`, transparent behind the column, laid over
it one scanline at a time through `lib/raster`'s one span composite before the
pointer. A frame of the ribbon therefore re-composes the pixels it
moved and never paints the column, and a keystroke never paints the ribbon.
Where a run of the surface is wholly clear the scene is encoded straight from
its own pixels, since laying nothing over it is the identity, and most of a
frame's strips lie outside the column.

The ribbon is painted, and every rectangle a round owes composed into the
frame, across a pool of a thread per online core: the composite in bands of
rows, each band holding a scanline of its own and composing its rows of every
owed rectangle, so a frame's dozens of narrow strips are shared out as one
region rather than one strip at a time.

The ribbon is kept clear of `AuthSurface::column_rect` — the column centred
on the screen, which no stage, keystroke or clock tick moves — so it runs
beneath the login column exactly as it runs beneath the screensaver's time,
rising until its light that shows meets it. Every line of text carries a
shadow in the ribbon's own black, so a long account name reaching past the
column, and the chrome along the top of the screen, which the ribbon is not
kept away from, stay legible. The screen is drawn in the dark theme whatever
the default appearance — dark ink on the ribbon's black would be unreadable.

The ribbon draws on whole frames of the display's own rate, at most thirty a
second (`SceneClock::frame_on`), paced by the clock every idle scene shares
(`tairix_theme::motion::SceneClock`), which also bounds how far a late wake
carries it; under reduced motion it holds still and asks for no frame at all. The
chrome is rebuilt only when the wall-clock minute turns, not on every frame the
ribbon wakes the loop for. A ribbon the heap will not give leaves the flat
desktop colour, audited `RIBBON_UNAVAILABLE`.

Nothing is loaded from disk and nothing is decoded, which is why the greeter
holds no filesystem authority and no spawn authority of any kind.

## Energy saving

A login screen left untouched for thirty minutes — no key, no pointer
report, not even a scroll — puts its display to sleep. The wait is the
greeter's own and fixed: the desktop's screensaver and display-off settings
belong to one user, and nobody is logged in.

- **It goes to rest first.** A fresh surface replaces the one up: the
  chooser as it first came up, with whatever was typed erased as the old
  surface drops, and no lockout shown. A half-typed secret does not outlive
  the person who walked away from it.
- **Then black, then off.** The screen is shown black and the
  display is asked to switch off through `lib/display`'s `DisplaySleep`, the
  same state machine the desktop's screensaver uses, audited `DISPLAY_ASLEEP`.
  A display with no power control, or one that refuses, is left showing the
  black instead (`DISPLAY_KEPT_BLACK`). Either way the display wakes on black
  rather than on the screen it went dark over.
- **Asleep, it costs nothing.** Once the display has taken the black nothing is
  presented, the ribbon does not move, the clock is not kept, and the park has
  no timeout.
- **The waking gesture reaches nothing.** Every record the drain reads while
  the screen sleeps is swallowed — motion still carries the pointer, so it
  comes back where the hand put it — then the display is switched back on and
  the screen arrives out of black through the entry veil, as it first did. A
  display that will not switch back on stays asleep (`DISPLAY_WAKE_REFUSED`),
  and the next input asks again.

If the greeter leaves while its display is off, the display service lights
it for the seat's next owner.

## The lockout is the account's

The authority meters each login name on its own, so the countdown the screen
shows belongs to the account it was reported for: it is shown, ticked and
enforced only while the screen asks about that account. Picking another
account never finds the first one's wait on its prompt or holding back its
secret, and going back to the first finds it still counting. The countdown is
`tairix_greeter::Cooldown`, the one the desktop's screen lock counts its own
down with.

## Degradation

A login screen that refuses to appear locks a user out of their own machine,
so every absence short of "there is no screen" is presented rather than
fatal:

| Absent | What happens |
|---|---|
| No account list — the authority is unreachable, or answered with something that is not a page | the chooser stands with its typed-name tile alone, audited `ACCOUNTS_UNAVAILABLE` |
| The authority unreachable when a secret is offered | the surface says so and keeps asking. It does **not** exit, so a transient fault cannot spend the authority's restart budget |
| No memory for the ribbon | the theme's flat desktop colour, audited `RIBBON_UNAVAILABLE` |
| A display that cannot or will not switch itself off | kept black while the screen sleeps, audited `DISPLAY_KEPT_BLACK` |
| A display that will not switch back on | the screen stays asleep, audited `DISPLAY_WAKE_REFUSED`; the next input asks again |
| A pointer that will not rasterise | no cursor is drawn, audited `POINTER_UNAVAILABLE`. The pointer still moves, still hit-tests, and the keyboard alone logs in regardless |
| No trusted clock | the clock's corner is empty. Never invented |
| No machine identity, or no host name | the identity names only what is known — `TAIRiX 0.0.0`, or `TAIRiX` alone |
| A refused, unqueryable, or zero-extent display mode; a refused frame region; a wait set that could not be built | **fatal** |
| Anything going wrong during the closing fade | the exit is still `0` — the login succeeded, and a cosmetic step may not strand it |

The fatal cases all mean the same thing: there are no pixels, or the only
way to keep going would be to busy-poll. Each states its reason on `stderr`,
audits `SCREEN_UNAVAILABLE`, and exits with the bring-up code that names
what was missing — after three such exits the authority runs the text login
instead, so the machine is always loggable into. No exit reason ever names
an account or anything about a secret.

A refusal and an unreachable authority read differently on screen, because
"wrong password" and "I could not ask" call for different reactions from the
person at the keyboard, but they conclude identically: still asking. Only a
verified secret finishes the screen — there is no cancel, no timeout, and no
guest path.

## Audit events

The service owns the reserved `EventId` range `19000..20000`; the
authority's own records for the same login are in its `10000..11000` range.

| Id    | Constant                | Meaning |
|-------|-------------------------|---------|
| 19001 | `SCREEN_READY`          | the seat is held, the mode is known, and the first frame is up |
| 19002 | `SCREEN_UNAVAILABLE`    | no screen could be brought up; the authority falls back to a text login |
| 19003 | `ACCOUNTS_UNAVAILABLE`  | the account directory could not be read; the chooser stands with its typed-name tile alone |
| 19004 | `VERDICT_RECEIVED`      | the authority answered an offered secret |
| 19005 | `AUTHORITY_UNREACHABLE` | a secret was offered and no verdict came back |
| 19006 | `RIBBON_UNAVAILABLE`    | the heap would not give the ribbon; the flat desktop colour stands behind the column |
| 19007 | `POINTER_UNAVAILABLE`   | the pointer artwork would not rasterise; the pointer works but is not drawn |
| 19008 | `DISPLAY_ASLEEP`        | the screen sat untouched for thirty minutes, so its display was switched off |
| 19009 | `DISPLAY_KEPT_BLACK`    | the display could not or would not switch off, so the sleeping screen is kept black |
| 19010 | `DISPLAY_WAKE_REFUSED`  | the display would not switch back on; the next input asks again |
| 19011 | `AUTHORITY_ON_LOOP`     | no worker can carry checks to the authority, so the screen waits for each answer |
| 19012 | `ZONES_UNAVAILABLE`     | the zone store could not be read, so the clock reads UTC |

## Tests

`cargo test -p tairix-greeter-service` exercises everything about *what the
screen does* behind the injected seams: a keystroke reaching a verdict, a
refusal becoming a countdown, an empty account list, the bounded and
malformed paging walks, the park deadline (including a sleeping screen
arming no timer), the drawn pointer and its damage, the kept surface (a move
that changes nothing paints once in total, a paint reuses the buffer it already
holds, and the frame it leaves is what a full repaint would have drawn), the
composition into the display's frame — at the stride it is handed with, and
refused untouched where it cannot hold the screen — what a busy or a silent
display is owed once it takes a frame, and
the closing fade — that it darkens monotonically to black within its budget,
that it ends on the clock and the budget alone so a stopped clock still lets
the login leave, that input during it is ignored, that the pointer fades with
the screen, that reduced motion is black at once, that a display which dims a
frame itself is drawn nothing for it and shows the same picture as one that does
not, and that one which refuses to is drawn it instead — the
ribbon (its column kept dark, a frame presenting only what it moved and
painting nothing of the column, no stale pixel after many frames, none under
reduced motion or while asleep), the sleep and wake (nothing before thirty
idle minutes, black before the switch, nothing armed while asleep, the waking
input reaching nothing, a half-typed secret erased, a display with no power
control kept black, a refused wake staying dark until the next input), and a
lockout held back only on its own account.
`tests/session_v1.rs`
additionally wires the transport seam straight to the authority's own
request handler — a test-only edge — so the two halves of one protocol are
proven against each other rather than each against its own mock.
