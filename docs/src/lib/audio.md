# `tairix-audio`

`lib/audio` is the **audio engine**: everything that decides *what samples
come out* (`plans/SOUND.md`). It is `no_std`, carries no `unsafe`, and
performs no I/O, opens no window and issues no syscall — bar the live
transport a program enables with feature `rt` — so every decision the stack
makes about a sample is testable on a host with no machine attached.

## Why it exists, and why it is not the service

The split between `lib/sound` and `lib/audio` is the tree's own precedent
applied: `lib/image` decodes picture files and `lib/raster` draws pixels, so
`lib/sound` decodes sound files and `lib/audio` moves samples. Neither knows
the other. A decoder answers PCM and has no idea a device exists; the engine
mixes PCM and has no idea a file format exists. The one place they meet is a
player.

`lib/audiochan` — the device-channel serve loop — is a separate crate for the
reason `lib/netchan` is separate from `lib/net`: a driver process must not
link the mixer. The driver serves; the mixer is the one client.

## The property everything else is shaped around

> A source of twenty-four bits or fewer, at unity gain, at a rate and channel
> map the device accepts, with no other stream live, reaches the device
> **bit-exact**.

This is why TAIRiX has no exclusive or bypass mode. Windows needs one because
its shared path resamples and re-quantises unconditionally; remove the cause
and the mode is unnecessary. The claim is a property of the one path, so each
stage is built to be the identity in that case rather than merely close:

| Stage | Why it is exact |
|---|---|
| `convert` | Every scale factor is a power of two, so a twenty-four-bit integer divides into `f32` and multiplies back with no rounding at all. |
| `volume` | `millibel_to_linear(0)` is a special case returning exactly `1.0`, not an exponential that lands near it. |
| `channel` | Equal layouts derive the identity matrix, whose `map` at unity gain is a `copy_from_slice`. |
| `resample` | An equal rate pair bypasses the filter entirely. A windowed sinc at unity is *very nearly* the identity, and "very nearly" would destroy the property. |
| `mix` | The **first** contributor is assigned into the accumulator rather than added to a zeroed one, because `0.0 + -0.0` is `+0.0`. |

`lib/audio/tests/bit_exact.rs` drives it over five encodings × five rates ×
five channel layouts × ten block lengths, through every stage a real playback
stream passes.

**The one documented exception.** A thirty-two-bit *integer* source carries
twenty-four bits of mantissa through the `f32` pivot, so its low eight bits do
not survive. That is stated rather than rescued: no consumer format produces
meaningful thirty-two-bit integer audio, and an `f64` accumulator would cost
every other path to save a case nobody can hear. The test asserts the bounded
error rather than skipping the format.

## Conversion, and where dither belongs

The pivot is `f32` normalised to full scale. `convert` is total over all
thirty-six (source, destination) pairs, implemented as decode-then-encode with
a straight copy where the two encodings are equal — writing thirty-six direct
converters beside the mixer's own pivot would be the same arithmetic spelled
twice.

Quantising to fewer bits than the material carried correlates the truncation
error with the signal, which is audible as distortion rather than hiss.
Triangular-probability dither of one destination step decorrelates it, and is
applied **only** where the destination is genuinely narrower — the mixer makes
that test from the contributors' own resolutions, bumped to the pivot's
twenty-four bits whenever more than one stream contributed or a stream came
through the resampler, because a sum carries content below every contributor's
own step.

The destination's step is the sink's **resolution**, not merely its
encoding's. A device that resolves fewer bits than its encoding carries — a
24-bit converter behind a 32-bit container, a 16-bit HDMI sink behind 24 —
states it in its endpoint facts, and the mixer dithers at that step and rounds
onto that grid (`SinkFormat::resolution`), so the bits the device ignores
encode as zero rather than being truncated by the device, undithered. A sink
replugged with another resolution moves a live mix onto its grid
(`Mixer::set_resolution`) without reconfiguring the device. A float encoding
has no grid and is never dithered.

## Untrusted samples

A mixer reads frames a client wrote into a shared region, so those bytes cross
a trust boundary. A `NaN` reaching a shared accumulator would silence every
other stream on the sink, and a float far outside full scale would swamp them.
Both are bounded at the boundary: a non-finite sample decodes as silence, an
out-of-scale one at the encoding's own full scale, and a twenty-four-in-
thirty-two word outside the twenty-four bits it claims to carry at that
encoding's full scale rather than at up to two hundred and fifty-six times it.
One tenant's numbers never bound another's.

## AC coupling

`AcCoupling` is the one-pole high-pass a line output's capacitor makes,
`y = x - x₋₁ + pole · y₋₁`: a source that drives a level rather than a
waveform, as an emulated sound chip does, passes through it to lose its DC
before it is resampled. Its state is the last input and output, so a
snapshot keeps it and takes it back only when both are finite.

## The one resampler

A polyphase Kaiser-windowed-sinc interpolator. There is exactly one in TAIRiX:
drivers never resample and clients never need to, so a second implementation
anywhere is a review blocker.

**The ratio never drifts.** The output position is an integer input frame plus
an integer remainder over the reduced denominator — 48 kHz into 44.1 kHz is
160/147 and the step is exactly that — so no floating-point accumulator is
advanced per sample and an hour of playback ends on precisely the frame the
arithmetic says.

**One mechanism, two cases.** The bank holds one row per denominator step
where the denominator fits, which covers every pair in the standard rate
family (147, 160, 320 and the telephony multiples): the phase lookup is then
an index and the interpolation weight between rows is exactly zero. A larger
denominator — a rate pair with no common factor, or the drifting ratio a
linked clock domain corrects against — shares the same stepping and reaches
its phase by interpolating between the two nearest rows, which is the
fractional-delay case. The code has one path; the exact case simply never
engages the interpolation.

**A drifting ratio is retuned, not restarted.** `Resampler::retune` carries a
stream onto a bank of a new ratio keeping the input frames it holds and the
output's place between them, so a linked domain's correction goes on without
the restart a new resampler would make audible. A bank of more taps reads the
frames the history no longer holds as silence until they pass.

**An output is one contiguous dot product.** Each channel's history is held
twice over, so no window wraps; the exact case reads its row straight from the
bank; and the taps are summed in independent lanes, so a decimating ratio's
long filter costs its multiplies rather than a chain of dependent additions.

**One windowed sinc.** `Lowpass` is the Kaiser-windowed sinc every bank is cut
from; band-limited synthesis that draws a level's changes, as an emulated
DAC's are, builds its steps from the same kernel rather than designing a
second.

**The figures are measured, not asserted.**

| | |
|---|---|
| Passband edge | `0.43` of the lower rate — 19.0 kHz at 44.1 kHz |
| Stopband edge | Nyquist of the lower rate, so nothing folds back into the band |
| Stopband rejection | **≥ 100 dB**, measured |
| Passband ripple | **< 0.1 dB**, measured |
| Taps per output | 96 when interpolating; scaled by the decimation factor when not, capped at 512 |

`resample_tests.rs` reassembles the prototype from the built bank's own
coefficients, evaluates its frequency response, and holds it to those
constants. A change to the tap count or the window that quietly degraded the
filter fails the suite rather than leaving this page lying.

A decimating filter must reach the stopband by the *output's* Nyquist, so its
transition is narrower in input-rate terms by exactly the decimation factor
and it needs proportionally more taps. The cap covers decimation to a fifth,
which is past every pair in the standard family; a steeper ratio widens the
transition rather than unbounding the work one output sample costs. The bank
depends on the ratio alone, so one bank per (source rate, sink rate) serves
every stream on a device rather than each carrying its own.

## Channel mapping

Every source position has a stated fan-out — itself where the sink carries it,
a documented pair of substitutes where it does not — and a pair of layouts
with no defined relationship is refused rather than guessed at. Every system
that "handles" a mismatch by copying channel zero into every output has
silently turned a surround mix into mud.

The surround-to-stereo coefficients are ITU-R BS.775's: centre and each
surround enter both fronts at one over root two. BS.775 excludes the
low-frequency channel from the downmix, so a sink without one drops it **by
rule** rather than by accident, and that is the only position with no
substitute. The side pair is the conventional extension of BS.775 to 7.1,
which the recommendation predates: sides prefer the rears' slot and otherwise
fold like them. A lone rear centre — 6.1's, or the one surround of a
four-channel layout — takes a surround pair at one over root two each, as
BS.775 folds 3/2 into 3/1, and splits into whichever pair a sink has the same
way, so it reaches each front at a half.

Upmixing synthesises nothing. A sink channel no source position reaches is
silent, because inventing a surround channel from a stereo recording is a
creative decision and not a conversion.

## The clock model

Every period a driver reports the pair (device frame position, the `Time64` it
was sampled at). A least-squares fit over a bounded window of those pairs
gives the device's *real* rate — 47 998.6 Hz for a card whose crystal says
48 000 — and the map between its frames and the wall clock. That map is what
makes gapless playback and A/V synchronisation arithmetic instead of a guess,
and it turns drift between two devices into a reported number rather than a
mystery nobody can debug.

The pairs come from a driver process and are treated as such: a position or a
timestamp that went backwards, or a pair implying a rate no converter runs at,
is refused and left out of the fit. Below eight observations, or where the fit
lands outside a plausible band around the nominal rate, the model **says it
does not know** and the nominal rate stands — a crystal is accurate to parts
per million, so a fit that says otherwise is measuring something else.

## The routing policy

A pure function from (role, whose room the device serves, which sink was
asked for) to what happens to a stream, so it is host-tested over the whole
cross-product rather than discovered by experiment. A program says what its
sound is *for* and nothing else; no process names appear anywhere.

`Room` is whose room a seat's devices serve, derived from the seat's
`DisplayLease` (`Room::from`): `Unclaimed` while no presenter holds the seat,
`Session` for the login session its holder lies within, and `Withheld` while it
changes hands. `admit` decides what the room does with a stream, for sinks and
sources alike, from whom the stream plays for (`Principal`): the machine, or a
login session — none for a daemon:

- An unclaimed room is anybody's, which is the headless case.
- The machine's own sound plays in every room: it announces a transition the
  machine made and carries no session's data, which is all a room withholds.
- A stream played for the session holding the seat is mixed.
- Any other is **held at a frame boundary and told so** (`Admission::Hold`),
  keeping its position, so a switch back resumes on the frame it stopped on. A
  departing user's music does not play into the arriving user's room, their
  recorder does not hear it, and neither silently vanishes.
- A playback `Notification` from outside the room is **dropped, not queued**
  (`Admission::Drop`): one that arrives ten minutes late is noise, and the role
  is what says so. Captured audio is never dropped for being late.
- A named sink that does not exist, and a machine with no configured default,
  are refusals rather than a sink picked arbitrarily.

Media steps aside for speech — a `Communication` or `Accessibility` stream on
the same sink attenuates it by 20 dB — and nothing else ducks. The rule reads
only which roles are live beside a stream, so it takes a `Roles` set rather
than a list of streams, and resolving an endpoint's gains allocates nothing.

## The volume model

Three gains — a stream's own, the router's ducking, and the endpoint's level —
in hundredths of a decibel, which is the unit a codec's own amplifier
capability word converts into without a scale factor. Each arrives as the
ABI's `AudioGain`, never above unity.

An endpoint's level is split once, by `endpoint_level`, between the device's
own control and a software remainder. The hardware setting is rounded to the
step *above* the target and never past the control's 0 dB point, so the
remainder software applies is always attenuation: rounding the other way would
leave software making the difference up with gain, on a path with no headroom
to spare. `stream_multiply` then folds the stream's gain, its duck and that
remainder into the one multiply the mixer applies to the stream; a mute is
zero. Where the level lands on the device's own grid — every whole decibel on
most codecs — the remainder is zero and, at unity, the multiply is exactly
one, which is how a volume setting and the bit-exact path coexist.

`typed_level` reads a level as a person types it — `-6`, `-3.5`, `-12dB` —
where configuration keeps to `AudioGain::parse`'s one spelling.

A volume control's travel is linear in decibels from the default floor to
unity: `level_at_permille` is the level a control at a point asks for and
`permille_of_level` where a level stands. `control_permille` is where an
endpoint's own control stands — at the bottom while it is muted, since nothing
is heard, and back at its level once unmuted — the one rule the icon bar's
volume panel and the Settings Sound pane both draw by.

## The stream client

The half a program links: open, attach the shared region, start and stop at
exact positions, drain, flush, read the clock, set gain and mute, read the
state, close, and park on the notify mailbox. It holds no capability, opens no
endpoint and issues no syscall — the IPC round trip and the park are the
caller's, supplied through the `AudioTransport` seam, which keeps the client
host-testable against a mock service and keeps this crate free of I/O.
`devices` walks the sinks or sources the caller may see by id, `streams` walks
every stream for the System Information service, and `set_control` makes a
device its direction's default or sets its level or mute. `ControlQueue` paces
those for an interactive surface: one round trip in flight, and a control asked
meanwhile replacing a waiting one of its kind for its device and going to the
back, so the default chosen last is the one applied last. `ask_confirmed` asks
for a settled change made by hand, and `landed` answers whether the listing of
the trip that carried it shows it applied — its device the default output,
sounding, at the level asked for — so the caller can let its listener hear the
new level. Only the newest such change is confirmed, and never one the service
refused; a change nobody hears — a mute, a choice of default — confirms
nothing, so it takes no earlier change's confirmation away.

A program supplies that seam with `live` (feature `rt`): `RtAudio` is the
service's rendezvous and its streams' notify mailboxes — each bound when a
grant names it, admitted to the audio service alone, so nobody else can forge a
stream's state into it, one the kernel would not admit let go again at once,
and let go when its stream closes, so the stream the service next hands that
slot binds it afresh on whichever transport opens it — and `LiveStream` is an
open stream with its shared ring, opened and attached in one step that closes
the stream again if the ring cannot follow. Each stream reads its own mailbox,
named by its grant, so one process may hold several at once. A program parking
on a wait-set of its own adds `LiveStream::notify_port` and takes notifications
with `take_notify`, which never parks.

A program that makes its sound as it goes — an emulator, a synthesiser — opens
a `Playback`: a 16-bit stream at the rate and channels asked, started, the rate
granted the program's to meet unless only the one asked will do; `Display`
says why one was refused, for the program to add what that means for it. Its
frames are appended as they come, and what the ring has no room for waits,
offered again ahead of each new block; only once the ring has taken what it
will are the oldest waiting frames let go past the bound, as a program that far
ahead must be steered back by the fill it reads. That storage is committed
before the stream opens and kept in one contiguous run, so holding sound
neither allocates nor rotates bytes, and a program with no memory for it opens
no stream. How much both hold is what the program paces by, `target` the fill
to keep; the pacing itself — running a machine just ahead of the stream,
steering a resampler, reporting a speaker's standing to a worker — stays the
program's own.

All that is queued is latency, so the target starts at the least, 43 ms: two
of the longest periods the service runs a device at, and a little. It deepens
once the program writes late. What was taken of the queue between the time it
was full and the write that refills it is how late the program can be, so the
target becomes that and 21 ms over, before a gap where the queue only came
close to one, and half as deep again where it was found dry; at most the ring,
four times the least. A program held up as long again is then not heard to be.
Each ten seconds of sound that needed less give an eighth of the difference
back. A program too slow to fill its queue is given one step more and no
other, since a longer queue would not make it faster. What drains while the
program has nothing to play is no lateness: `rest` says so, and a program not
listening rests. A clock-paced program makes no more sound than time passes,
so a queue it lets run dry is filled to the target with silence ahead of its
next sound: one gap, where a shallow queue would run dry again and again.

A `Playback` is opened for the program's own wait-set and the token its
notices wake it under (`PlaybackRequest::wakes`, a `Wakes`), and for what
paces the program (`Pace`): its notices, which wake it to write, or a clock
of its own. Its notices rest at first: `set_listening` watches them, taking
what came meanwhile, or sets them aside, and asks the kernel nothing where
they are as asked already, so a program decides it every turn of its loop
from what its sound is doing; `woke` takes them as they wake it and offers
what waits to the ring again. The service tells a live stream its ring moved
every period, whether or not it holds anything, so a program whose sound has
stopped — paused, stopped in a debugger, or silent with nothing queued —
rests it, and an idle program is woken by none. Resting only saves wakes, so
the kernel's refusal to rest leaves the stream playing, and so does its
refusal to watch a clock-paced one, which plays on as it is written; either
is said once until the kernel next makes a change, and asked again only once
the change is wanted afresh, not every turn it stays wanted. Refusing to watch a stream
whose program writes it only as its notices wake it would leave nothing to
wake it, so that stream is let go (`Unheard::Deaf`), as is one a notice says
will move no frame again — the device gone (`DeviceOffline`), the service no
longer reading it (`BrokenPipe`), or a notice that cannot be taken at all
(`Unheard::Ended`) — the program going on silently rather than waiting on
sound that will not come. `play` and `woke` say why a stream is to be let
go the same way.

Opening and closing a stream are calls to the service, which may stop
answering, so an interactive program makes them on an audio worker of its
own (`AudioWorker`, made by `audio_worker`): never its window loop, and
never the worker that keeps its state, so a service that stops answering
holds neither a frame nor a write-back. `ask_stream` asks the worker for a
stream, under a token the program names it by, and the answer comes back
under that token (`AudioDone::Opened`). `Closings::let_go` takes a stream's
notices off the wait-set, lets go of what waited, and holds the stream until
the loop hands it to the worker (`hand_to`), closing one at once only where
there is no memory to hold or queue it; the kernel's refusal to set its
notices aside and the service's to close it are said
(`AudioDone::Closed`), that stream being the service's until the program
ends. Its mailbox is let go before the close, since the service may hand it
to the next stream opened. A program about to end waits on none of its audio
worker's jobs: the service retires the streams of a program gone. What the
backlog keeps, how deep the queue is (`cushion`), how a mailbox is bound and
admitted and when it is watched (`mailbox`), are pure, so their rules are
host-tested.

The service drops no notification for want of room in the mailbox: it holds
the rest until the client drains, folded so the client learns where its stream
now stands ([the notify port](../abi/audio.md)), so a drain takes what is
waiting and asks the service nothing.

## `audio:` targets

`target::AudioTarget` reads the references `plans/ALIAS.md` reserves for
audio: `audio:sink/default` and `audio:source/default`, which the stream ABI
spells as device zero; `audio:sink/<id>` or `audio:source/<id>` for the
identity `Enumerate` reported this boot; and `audio:sink/<location>` or
`audio:source/<location>` for a device wherever it is, which is the form a
setting keeps. `AudioTarget::at` spells a device by its location and `resolve`
finds the device a target names among those listed now. An identity and a
location each have one spelling, and a guard, facet or query names no device,
so each is refused rather than ignored.

A client names the **frame** its samples belong at. Where that is ahead of
what the ring already carries, the distance is closed with the format's own
silence first, so the position the service reads never lies about where the
samples that follow belong. Where it is behind, the write is refused: those
frames are published and may already have been played, and quietly dropping
the request would leave the caller believing they were not.

## Performance and memory

Every working buffer is allocated when a sink is configured and reused, so the
per-period path allocates nothing, locks nothing, and does work bounded by
(live streams × period frames). Glitchless output is then a property of the
arrangement rather than of the machine's mood.

A mixer's buffers are tens of kibibytes per sink. A resampler holds only its
per-channel history — a few kibibytes — because the coefficients live in the
shared bank. A bank is bounded by its phase and tap caps together, so no rate
pair a client asks for can demand an unbounded coefficient table.

**The state is per stream and the bank is per rate pair, so they are separate
objects.** A resampler is *driven over* a bank rather than holding one: a
service keeping both in one stream record would otherwise need a
self-reference, and building a resampler per period would reset the filter
memory every period — an audible discontinuity at every boundary. A bank of
the wrong ratio is refused rather than filtered over, because the alternative
is wrong audio with nothing reporting it.

**The mixer folds an iterator, not a slice.** Its contributions arrive as an
iterator walked exactly once, so a service whose live streams live in its own
records mixes them without building a per-period collection — which is the one
place an otherwise allocation-free period path would have had to allocate.

The sample-conversion kernel is resolved once through `lib/cpuops`, under that
framework's capability gate and mandatory self-verify against the portable
reference. There are no accelerated candidates today — the portable kernel is
a per-sample shift and multiply the compiler already vectorises — and the seam
exists so one can be added under the gate rather than beside it.
