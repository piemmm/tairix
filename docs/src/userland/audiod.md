# Audio service (`audiod`)

`userland/system/audiod` is the one mixer, router and audio authority
(`plans/SOUND.md` SND4). It is the **sole holder of `CAP_AUDIO_DEVICE`** and
the only process that speaks `audiochan-v1`; every program plays or records
through `audio-v1`, and there is no second path.

One system service, not one per user. The device is machine state, so the
arbiter is a machine service with per-seat routing and per-principal
accounting — a per-user daemon is precisely the design that cannot arbitrate
between two logged-in users over one piece of hardware.

## The path a sample takes

```
program ──audio-v1──▶ audiod ──audiochan-v1──▶ driver process ──▶ hardware
        client ring              device ring
```

A client creates its own PCM ring and `shm_grant`s it inward; `audiod` creates
the *device* ring and grants it outward to the driver. The two directions are
spelled separately in the service's region seam, so a handle of unstated
provenance can never be mistaken for either.

Frames move on the device's own period interrupt and nothing else. The driver
services its ring from that interrupt and sends one notification carrying the
`(frame position, monotonic time)` pair; `audiod` folds that pair into the
endpoint's clock model and refills. A pair arriving while the endpoint is not
clocking, or sampled before its configuration was attached — on the one
monotonic clock the driver and `audiod` both read — belongs to a
configuration it no longer runs and is not folded in, however late it
arrives.
There is no audio tick anywhere in the system, and nothing polls.

A client's wake is never dropped because its mailbox refused it. One the
mailbox had no room for, or that this service's own IPC budget refused, is held
and sent when the mailbox's room member reports room; one the kernel had no
memory for waits on a one-shot pause, since nothing reports memory freeing. A
stream owes its client at most one wake of each kind — the newest
`SpaceAvailable` and `StateChanged` supersede the one held, and a held `Xrun`
absorbs the next, its frames summed — so a client that falls behind costs a
bounded store, sized when the stream opens so the period path allocates
nothing, and hears what is held in the order it happened. A closed stream's
held wakes go with it; a wake refused for good is given up and recorded (event
30037) each time the running total doubles.

The first stream on an endpoint programs its period: half that stream's
latency target, so a ring two periods deep holds it, but never longer than
20 ms (`MAX_PERIOD_MS`), clamped into what the device will do. A sink's
monitor asks for none, so a sink it alone rides runs at the longest. The
period is every stream's on the endpoint, so a client buffering deeply — a
notification queueing its whole sound, a player saving power — never makes
every later stream that late; its own ring still holds all it asked for.

## What it composes

Every decision about *what samples come out* is `lib/audio`'s:

| Stage | Where |
|---|---|
| Which sink a stream lands on | `route::route` |
| What the seat's room does with a stream | `route::admit`, over `route::Room` |
| The ducking rule | `route::duck_millibel` |
| Source layout onto sink layout | `ChannelMatrix::derive`, once at open |
| The one rate conversion | `Resampler` over a `FilterBank` shared per rate pair |
| Summing and the one quantisation | `Mixer` |
| Four gains into one multiply | `volume::endpoint_level`, then `volume::stream_multiply` |
| What a device's rate actually is | `ClockModel` |

## Real-time discipline

Every buffer is allocated at stream-open or device-configure and reused. The
per-period path allocates nothing: it reads each client ring into that
stream's own scratch (so exactly one shared region is borrowed at a time) and
folds the live streams into the mixer as an *iterator* rather than building a
per-period collection. Its memory is pinned so an audio buffer never reaches
swap, and its mixing path runs at real-time priority; a machine that refuses
either is told so on the log and served anyway.

## Accounting

A running stream with nothing queued contributes silence for exactly the
frames it missed and takes the under-run — the device would otherwise run dry,
which is strictly worse and is what its driver would report instead. A
*draining* stream is different: the pump emits only the frames it genuinely
has, so a drain's tail is a short chunk rather than a padded one, unless a
monitor keeps the sink clocking. The position
never lies, so a client resynchronises exactly rather than drifting.

A client that corrupts its own ring — positions no producer could publish —
faults that stream alone: it is told `Faulted`, it moves no frame again, the
stream and its owner are recorded (`STREAM_FAULTED`), and every other
principal's sound, and the device, carry on. The endpoint then settles as at
any stream's stop: the gains of what is left live are rebalanced, and with
nothing left live the device winds down. A *device* ring is the driver's and
the mixer's, so a fault there is the device's, and loses it.

## An endpoint's configuration

The first stream opened on an endpoint configures it, and the configuration
stays while any stream is open on it — a sink's monitor apart, which never
chooses how its sink runs. An open is refused whatever its record would
refuse — a ring no period the stream would be mixed in fits, a layout with
nowhere to go, no room to hold it — before its endpoint is programmed, and
one refused only once the device's grant is in hand leaves the endpoint as
it was. When nothing on it is live — every stream paused,
drained, idle or held — its clock is stopped, so the device takes no
interrupts. A sink first plays out what the device already holds:
those frames were mixed before the last stream stopped, so a resume is exact,
and held in the device they would play into whatever starts next. A source
stops at once and drops what it captured past its streams' positions. A paused
stream resumes into the configuration it left, at the frame it stopped on, and
a stream reaching a stop it scheduled winds the endpoint down the same way.
The last stream's close hands the endpoint back to the driver. A stream that
goes live while the device is playing out a drain is clocked again when the
drain completes, rather than left on a stopped device.

A stop may be scheduled before the stream starts: a start keeps a stop that
lies ahead of it, so a client can name a segment's end before the device
moves.

## A changing connector

On binding a device `audiod` names a device-wide notify port with `Watch`, so
a jack change reaches it whether or not a stream plays there, and on each one
it reads that endpoint's facts again. Its streams play on while the new facts
still admit the configuration they run under — the format, the channel layout
and the rate — mixed onto the grid of the resolution the new sink states.
Otherwise the endpoint is lost to them alone: each holds its
position as `DeviceLost`, the endpoint's region is released for the next
stream to configure afresh, and the loss is recorded (`ENDPOINT_CHANGED`).
Facts that cannot be read, or that turn the endpoint's direction around, lose
the device.

## Following the seat

A seat's speakers and microphones serve the room its display lease describes.
`audiod` subscribes to the boot seat's `DisplayLease` notice — readable only by
the services owning the seat's devices — and on every edge recomputes the room
(`route::Room`) and re-decides every stream with `route::admit`:

| The seat | The room | Whose streams move |
|---|---|---|
| held by a process a login session encloses | `Session` | that session's |
| held by a presenter in a login session no stream is in (the login screen) | `Session` | nobody's |
| being handed between presenters | `Withheld` | nobody's |
| with its text console, or never held | `Unclaimed` | anybody's — the headless case |

Whatever the room, a sound the machine plays for a transition of its own
(`route::Principal::Machine`) moves: it carries no session's data, which is
all a room withholds.

Before the room changes, every clocking source hands what it has captured to
the streams the old room admitted. Then a stream outside the room is **held at
a frame boundary and told**
`SeatInactive` — a paused one too, so a paused player can say why playing on
would wait. On the switch back it resumes from the exact frame. A departing
session's music does not play into the arriving session's room, its recorder
does not hear it, and neither silently vanishes; what the device was already
handed plays out rather than waiting for the next room. A notification outside
the room is noise by the time the room is its own, so what it queued, and what
it writes while outside, is dropped — the jump in its position says exactly
which frames went — and one draining when the room left it is over. Opening
or starting a notification outside the room is refused `SeatNotOwner`, so a
client is never told a sound was accepted that will not be heard.

Until the lease is first read the room is nobody's (fail closed), and a lease
that cannot be read leaves it so, saying why (`NOTICE_UNAVAILABLE`). Each room
change is recorded (`ROOM_CHANGED`).

## The recording indicator

Whenever the number of capture streams moving frames changes — a capture
started, stopped, closed, held or released by the room, or lost with its
device — `audiod` publishes it as the `AudioCapture` notice, which only the
holder of its reserved rendezvous may publish and anyone may read. The session
draws its recording indicator from it, so no program can hide its own
recording. A sink's monitor counts as a capture, so recording the desktop's
sound raises the indicator as a microphone does.

## A sink's monitor

A capture stream may hear a sink's own mix — a screen recording's desktop
sound (`plans/CAPTURE.md`). Its device id is the sink's with `MONITOR_FLAG`
set (`CaptureSource::Monitor`, zero naming the default sink's), and it opens
through the same capture path with the same stream ABI.

* **The gate.** `CAP_AUDIO_CAPTURE`, and the caller's login session holding
  the room the sink serves: `PermissionDenied` without the one, `SeatNotOwner`
  without the other. An unclaimed room is anybody's to play into, so a
  monitor there would hear every principal's sound: it is refused, and a live
  monitor is held whenever the room is not its session's. Every open, refusal
  and close is recorded (`MONITOR_OPENED`, `MONITOR_REFUSED`,
  `MONITOR_CLOSED`).
* **What it hears.** Each period the device is given, as it was before the
  sink's own level and mute, so a recording does not follow the speaker's
  volume: the device's period itself where the mixer took none of that level,
  otherwise the period mixed again by a mixer of the tap's own, so the device
  is given the same frames whether or not it is monitored. It reaches its
  client as a source's period does, through the stream's own matrix and the
  one resampler, and it ducks no media. A tap that cannot make that mix faults
  the monitors alone (`STREAM_FAULTED`); the device plays on.
* **How its sink runs.** Never as a monitor asks, or the device would be given
  other frames for being monitored. One opened on an idle sink has it run as
  no stream asked — at its rate nearest 48 kHz, in its widest encoding, with
  its longest period — and the first stream to play where only monitors ride
  has the sink configured afresh as that stream alone would, unless it asks
  what the sink already runs; the monitors move onto it where they stand. A
  monitor's ring holds two of the longest period any stream could have its
  sink run at. An open refused there changes nothing: what its record would
  refuse is refused before the sink is touched, and one refused only by the
  device's grant or an allocation has the sink configured again as it ran,
  its monitors moved back onto it.
* **Back-pressure.** A reader that falls behind takes the over-run, counted as
  a capture's is; the device never waits on it.
* **Its clock.** A live monitor keeps its sink clocking, silent when nothing
  plays, so it hears the sink's own timeline, and the sink is never drained
  beneath it: a drain beside it has its tail padded with silence and is over,
  `Idle`, once the device's position passes the frame its last one ends on,
  the sink clocking on. The device is drained only when no monitor rides it.
  A monitor's own drain is over at once.

## Device controls

`SetDefault`, `SetLevel` and `SetMute` are admitted for the room's tenant: the
login session holding a `Session` room, anybody in an `Unclaimed` one, nobody
while it is `Withheld` (`SeatNotOwner`). Each tenant's levels, mutes and
default preferences are kept against it, keyed by location (`controls.rs`), so
a returning session's controls are in force again before any of its held
streams resumes. A session's controls are forgotten once it neither holds the
room nor owns a stream; the unclaimed room's never are.

A level is programmed into the device's control where it has one and the
mixer applies the remainder; a control the driver refuses as unsupported
falls back to the mixer, and any other refusal loses the device. A direction's
default is the live endpoint the tenant prefers, else the one the machine's
baseline prefers, else the first bound of those likeliest to reach a listener
(a connector with something plugged in, then one that cannot tell, then one
known empty), chosen again whenever a device is bound, lost or reaped, a
connector changes, the room moves, or a preference changes. The baseline —
the preferred sink and source and the level every endpoint starts at — is
delivered by the device manager from `system.conf`.

A lost device is never a default and is never listed, and is reaped once no
stream rides it: its slot is the next bind's, and the port its driver woke the
service on goes back with it, as it does when a driver refuses to be bound. A
channel already bound is recognised before anything is made for it, so a device
manager that restarts may offer every channel again. Each change to a device or its
controls moves a count the `AudioDevices` notice publishes, which the desktop
session follows to remember its user's choices. The count resumes one past the
value already on the board (`tairix_rt::changenotice`), so a restarted service's
first announcement always reaches its subscribers.

## Authority

* **Playback needs no capability.** The authorisation is that the caller's
  login session holds the seat whose room the device serves, decided by the
  one routing policy from the kernel-attested origin — at open, and again for
  every live stream each time the lease moves. A capability every program
  would hold is not a boundary.
* **Capture demands `CAP_AUDIO_CAPTURE`**, read from the caller's attested
  capability summary at stream open and never from anything the caller said.
  A sink's monitor demands it too, and the room its sink serves.
* **Playing for the machine or another session is the cue authority's
  alone.** A stream's tenancy (`audio-v1`) other than the caller's own is
  admitted only from `soundd`'s attested service account, and only for a
  notification it plays; anyone else is refused and recorded
  (`TENANCY_REFUSED`). The machine's own sound plays whoever holds the room;
  another session's only while that session holds it, so `audiod` is the one
  check and `soundd`, which cannot see the seat, does not try.
* **Adopting or retiring a driver's channel, and delivering the baseline,
  demand `CAP_DRV_LOAD`.** The authority to put a driver on the machine is
  exactly the authority to tell the mixer about one, so no third capability
  is minted: `devmgr` holds it, and an ordinary program cannot reach these
  operations at all.
* **Device controls need no capability**: the room's tenancy is the boundary,
  as it is for playback.
* **Listing every stream demands `CAP_SYSINFO_INTROSPECT`**, held by the
  System Information service, which scopes the streams to their owners.

A stream id is a service-issued token checked against the process instance
that opened it, as the kernel attests it, so a guessed id reaches nothing and
a later process given the same pid reaches nothing of its predecessor's. A
stream ends with that instance: the service watches its exit before it answers
the open — one already gone, or that cannot be watched, has the stream taken
back — and closes every stream it held when it ends. Every capture or monitor
grant **and refusal**,
every device bound or lost, every default-device change, every device control
changed **or refused**, and every baseline adopted lands on the hash-chained
audit log with a stable event id — "who tried" is the question an incident
asks.

## Not yet

Every device is the boot seat's: no device is assigned to a seat of its own.
